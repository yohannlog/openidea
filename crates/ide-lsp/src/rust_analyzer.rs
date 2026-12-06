//! rust-analyzer's own requests (Expand Macro, Parent Module, Open Cargo.toml, external
//! documentation, Join Lines, Move Item, Reload Workspace, Rebuild Proc Macros). Each one
//! returns `None` when rust-analyzer does not serve the document, so the editor can fall back
//! to its own behaviour or tell the user.

use crate::types::{EditCaret, ExpandedMacro, ItemEdits};
use crate::{DEFAULT_TIMEOUT, LspManager, Target, convert};
use ide_core::{CancellationToken, DocId, IdeError, IdeResult, Location, Pos, Range, TextEdit};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;

pub(crate) const SERVER: &str = "rust-analyzer";
const EXPAND_MACRO: &str = "rust-analyzer/expandMacro";
const PARENT_MODULE: &str = "experimental/parentModule";
const OPEN_CARGO_TOML: &str = "experimental/openCargoToml";
const EXTERNAL_DOCS: &str = "experimental/externalDocs";
const JOIN_LINES: &str = "experimental/joinLines";
const MOVE_ITEM: &str = "experimental/moveItem";
const RELOAD_WORKSPACE: &str = "rust-analyzer/reloadWorkspace";
const REBUILD_PROC_MACROS: &str = "rust-analyzer/rebuildProcMacros";
/// Reloading runs `cargo metadata` and rebuilding runs the build scripts: both can take a while.
const WORKSPACE_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Deserialize)]
struct RawExpandedMacro {
    name: String,
    expansion: String,
}

/// rust-analyzer's `SnippetTextEdit`: a text edit whose text marks the caret with `$0`
/// when `insertTextFormat` is 2.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SnippetTextEdit {
    range: lsp_types::Range,
    new_text: String,
    #[serde(default)]
    insert_text_format: Option<u8>,
}

const SNIPPET: u8 = 2;

/// The edits as plain text and where the first `$0` put the caret. Only the tab stop is
/// removed: the rest of a moved item is Rust source, whose backslashes and `$` stay as they are.
fn snippet_edits(edits: Vec<SnippetTextEdit>) -> (Vec<lsp_types::TextEdit>, Option<EditCaret>) {
    let mut caret = None;
    let edits = edits
        .into_iter()
        .enumerate()
        .map(|(i, e)| {
            let mut text = e.new_text;
            if e.insert_text_format == Some(SNIPPET) {
                let marker = ["${0}", "$0"].into_iter().find_map(|m| text.find(m).map(|at| (at, m.len())));
                if let Some((at, len)) = marker {
                    text.replace_range(at..at + len, "");
                    if caret.is_none() {
                        let offset = text[..at].encode_utf16().count() as u32;
                        caret = Some(EditCaret { edit: i as u32, offset });
                    }
                }
            }
            lsp_types::TextEdit { range: e.range, new_text: text }
        })
        .collect();
    (edits, caret)
}

/// The URL of `experimental/externalDocs`: a string, or `{ web, local }` for clients that
/// declare `localDocs`.
fn external_docs_url(answer: &Value) -> Option<String> {
    match answer {
        Value::String(url) => Some(url.clone()),
        Value::Object(o) => o.get("web").and_then(Value::as_str).map(str::to_owned),
        _ => None,
    }
    .filter(|url| !url.is_empty())
}

impl LspManager {
    /// The rust-analyzer instance serving `doc`, once it is ready.
    async fn rust_analyzer(&self, doc: DocId) -> IdeResult<Option<(crate::DocSnap, Target)>> {
        let snap = self.snapshot(doc)?;
        let servers: Vec<_> = snap.servers.iter().filter(|s| s.name == SERVER).cloned().collect();
        let target = self.ready_targets(&servers, |_| true).await.into_iter().next();
        Ok(target.map(|t| (snap, t)))
    }

    /// The recursive expansion of the macro call at `pos`. `Ok(None)` without rust-analyzer;
    /// an invalid-input error when `pos` is not in a macro call.
    pub async fn rust_expand_macro(
        &self,
        doc: DocId,
        pos: Pos,
        cancel: CancellationToken,
    ) -> IdeResult<Option<ExpandedMacro>> {
        let Some((snap, t)) = self.rust_analyzer(doc).await? else { return Ok(None) };
        let found: Option<RawExpandedMacro> =
            self.call(&t, EXPAND_MACRO, snap.pos_params(&t, pos), Some(&cancel), DEFAULT_TIMEOUT).await?;
        let found = found.ok_or_else(|| IdeError::invalid("Place the caret in a macro call"))?;
        Ok(Some(ExpandedMacro { name: found.name, expansion: found.expansion }))
    }

    /// The module (or modules) declaring the file or item at `pos`. `Ok(None)` without rust-analyzer.
    pub async fn rust_parent_module(
        &self,
        doc: DocId,
        pos: Pos,
        cancel: CancellationToken,
    ) -> IdeResult<Option<Vec<Location>>> {
        let Some((snap, t)) = self.rust_analyzer(doc).await? else { return Ok(None) };
        let found: Option<lsp_types::GotoDefinitionResponse> =
            self.call(&t, PARENT_MODULE, snap.pos_params(&t, pos), Some(&cancel), DEFAULT_TIMEOUT).await?;
        let conv = self.conv(t.enc());
        Ok(Some(found.map(|r| convert::goto_response(&conv, r)).unwrap_or_default()))
    }

    /// The `Cargo.toml` of the package that owns `doc`. `Ok(None)` without rust-analyzer or a manifest.
    pub async fn rust_open_cargo_toml(&self, doc: DocId, cancel: CancellationToken) -> IdeResult<Option<Location>> {
        let Some((snap, t)) = self.rust_analyzer(doc).await? else { return Ok(None) };
        let params = json!({ "textDocument": snap.ident() });
        let found: Option<lsp_types::Location> =
            self.call(&t, OPEN_CARGO_TOML, params, Some(&cancel), DEFAULT_TIMEOUT).await?;
        let conv = self.conv(t.enc());
        Ok(found.and_then(|loc| conv.location(&loc)))
    }

    /// The docs.rs or doc.rust-lang.org page of the item at `pos`. `Ok(None)` without
    /// rust-analyzer or a page.
    pub async fn rust_external_docs(
        &self,
        doc: DocId,
        pos: Pos,
        cancel: CancellationToken,
    ) -> IdeResult<Option<String>> {
        let Some((snap, t)) = self.rust_analyzer(doc).await? else { return Ok(None) };
        let answer: Value =
            self.call(&t, EXTERNAL_DOCS, snap.pos_params(&t, pos), Some(&cancel), DEFAULT_TIMEOUT).await?;
        Ok(external_docs_url(&answer))
    }

    /// The edits that join the lines of each range, as rust-analyzer understands Rust
    /// (merging `use` trees, removing a trailing comma…). `Ok(None)` without rust-analyzer.
    pub async fn rust_join_lines(
        &self,
        doc: DocId,
        ranges: Vec<Range>,
        cancel: CancellationToken,
    ) -> IdeResult<Option<Vec<TextEdit>>> {
        let Some((snap, t)) = self.rust_analyzer(doc).await? else { return Ok(None) };
        let ranges: Vec<_> = ranges.into_iter().map(|r| snap.range(&t, r)).collect();
        let params = json!({ "textDocument": snap.ident(), "ranges": ranges });
        let edits: Option<Vec<lsp_types::TextEdit>> =
            self.call(&t, JOIN_LINES, params, Some(&cancel), DEFAULT_TIMEOUT).await?;
        Ok(Some(self.conv(t.enc()).text_edits(&snap.path, edits.unwrap_or_default())))
    }

    /// The edits that move the item (function, impl, match arm, statement…) at `range` one
    /// place up or down, and where the caret goes. No edits when there is nothing to move
    /// there; `Ok(None)` without rust-analyzer.
    pub async fn rust_move_item(
        &self,
        doc: DocId,
        range: Range,
        up: bool,
        cancel: CancellationToken,
    ) -> IdeResult<Option<ItemEdits>> {
        let Some((snap, t)) = self.rust_analyzer(doc).await? else { return Ok(None) };
        let params = json!({
            "textDocument": snap.ident(),
            "range": snap.range(&t, range),
            "direction": if up { "Up" } else { "Down" },
        });
        let edits: Option<Vec<SnippetTextEdit>> =
            self.call(&t, MOVE_ITEM, params, Some(&cancel), DEFAULT_TIMEOUT).await?;
        let (edits, caret) = snippet_edits(edits.unwrap_or_default());
        Ok(Some(ItemEdits { edits: self.conv(t.enc()).text_edits(&snap.path, edits), caret }))
    }

    /// Asks rust-analyzer to reload the Cargo workspace (`reload`) or to rebuild build
    /// scripts and proc macros. `false` without rust-analyzer serving `doc`.
    pub async fn rust_workspace_command(&self, doc: DocId, reload: bool, cancel: CancellationToken) -> IdeResult<bool> {
        let Some((_, t)) = self.rust_analyzer(doc).await? else { return Ok(false) };
        let method = if reload { RELOAD_WORKSPACE } else { REBUILD_PROC_MACROS };
        let _: Value = self.call(&t, method, Value::Null, Some(&cancel), WORKSPACE_TIMEOUT).await?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::{EditCaret, SnippetTextEdit, external_docs_url, snippet_edits};
    use serde_json::json;

    fn edit(text: &str, snippet: bool) -> SnippetTextEdit {
        SnippetTextEdit {
            range: lsp_types::Range::default(),
            new_text: text.to_owned(),
            insert_text_format: snippet.then_some(2),
        }
    }

    #[test]
    fn a_moved_item_keeps_its_source_and_the_caret_lands_on_the_tab_stop() {
        let (edits, caret) =
            snippet_edits(vec![edit("fn a() {}\n", false), edit("$0fn b() { println!(\"é\\n{}\", $x); }\n", true)]);
        assert_eq!(edits[0].new_text, "fn a() {}\n");
        assert_eq!(edits[1].new_text, "fn b() { println!(\"é\\n{}\", $x); }\n");
        assert_eq!(caret, Some(EditCaret { edit: 1, offset: 0 }));

        let (edits, caret) = snippet_edits(vec![edit("let é = 1;\n${0}x", true)]);
        assert_eq!(edits[0].new_text, "let é = 1;\nx");
        assert_eq!(caret, Some(EditCaret { edit: 0, offset: 11 }));
    }

    #[test]
    fn plain_edits_leave_dollar_zero_alone() {
        let (edits, caret) = snippet_edits(vec![edit("macro $0", false)]);
        assert_eq!(edits[0].new_text, "macro $0");
        assert_eq!(caret, None);
    }

    #[test]
    fn external_docs_are_a_url_or_its_web_part() {
        assert_eq!(external_docs_url(&json!("https://docs.rs/a")).as_deref(), Some("https://docs.rs/a"));
        assert_eq!(
            external_docs_url(&json!({ "web": "https://docs.rs/b", "local": "file:///b" })).as_deref(),
            Some("https://docs.rs/b")
        );
        assert_eq!(external_docs_url(&json!({ "local": "file:///b" })), None);
        assert_eq!(external_docs_url(&json!("")), None);
        assert_eq!(external_docs_url(&json!(null)), None);
    }
}
