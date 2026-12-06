/**
 * rust-analyzer's own requests as editor actions: Parent Module, Open Cargo.toml, external
 * documentation, Reload Workspace and Rebuild Proc Macros, plus the Rust side of Join Lines and
 * Move Statement (which fall back to the editor's own behaviour where rust-analyzer does not serve
 * the file).
 */
import type { EditorView } from "@codemirror/view";
import { EditorSelection, type TransactionSpec } from "@codemirror/state";
import { openCodeLocation } from "@/editor/api";
import { commands, nextRequestId, type ItemEdits, type Location, type TextEdit } from "@/platform/ipc";
import { openExternalUrl } from "@/platform/openUrl";
import { tx } from "@/platform/i18n";
import { docOf, lspRequest, reportLspError } from "./lsp";
import { offsetToPos, offsetsToRange, rangeToOffsets, textEditsToChanges } from "./positions";
import { showHint } from "./hint";
import { caretAnchor, openPopup } from "./popupStore";
import { locationItems, navigateTo } from "./navigation";

export const RUST_WHEN = "editorLangId == rust";

/** The Rust document of `view`, or null (with a hint) elsewhere. */
function rustDoc(view: EditorView) {
  const doc = docOf(view);
  if (doc?.language === "rust") return doc;
  showHint(view, tx("This action is available in Rust files"));
  return null;
}

function notServed(view: EditorView) {
  showHint(view, tx("rust-analyzer is not running for this file"), { tone: "error" });
}

/** Navigate › Parent Module: the `mod` item declaring this file or the module at the caret. */
export async function gotoParentModule(view: EditorView) {
  const doc = rustDoc(view);
  if (!doc) return;
  const head = view.state.selection.main.head;
  try {
    const pos = offsetToPos(view.state.doc, head);
    const found = await lspRequest(() => commands.lspRustParentModule(nextRequestId(), doc.doc, pos));
    if (found === null) return notServed(view);
    await openModules(view, found, head);
  } catch (e) {
    reportLspError(view, e, true);
  }
}

/** One module opens; several (a file included from more than one place) offer a chooser. */
async function openModules(view: EditorView, locs: Location[], at: number) {
  if (locs.length === 0) {
    showHint(view, tx("No parent module found"), { tone: "error" });
    return;
  }
  if (locs.length === 1) {
    await navigateTo(locs[0]!);
    return;
  }
  const count = locs.length;
  openPopup({
    kind: "list",
    anchor: caretAnchor(view, at),
    title: tx`Choose Parent Module (${count} found)`,
    items: await locationItems(locs),
  });
}

/** Opens the `Cargo.toml` of the package owning the file. */
export async function openCargoToml(view: EditorView) {
  const doc = rustDoc(view);
  if (!doc) return;
  try {
    const found = await lspRequest(() => commands.lspRustOpenCargoToml(nextRequestId(), doc.doc));
    if (!found) {
      showHint(view, tx("No Cargo.toml found for this file"), { tone: "error" });
      return;
    }
    await openCodeLocation(found.path, { line: found.range.start.line, col: found.range.start.col });
  } catch (e) {
    reportLspError(view, e, true);
  }
}

/** Opens the docs.rs or doc.rust-lang.org page of the item at the caret in the browser. */
export async function openExternalDocs(view: EditorView) {
  const doc = rustDoc(view);
  if (!doc) return;
  try {
    const pos = offsetToPos(view.state.doc, view.state.selection.main.head);
    const url = await lspRequest(() => commands.lspRustExternalDocs(nextRequestId(), doc.doc, pos));
    if (!url) {
      showHint(view, tx("No documentation page for the item at the caret"), { tone: "error" });
      return;
    }
    await openExternalUrl(url);
  } catch (e) {
    reportLspError(view, e, true);
  }
}

/** Reload Cargo Workspace (`reload`) or Rebuild Build Scripts and Proc Macros. */
export async function rustWorkspaceCommand(view: EditorView, reload: boolean) {
  const doc = rustDoc(view);
  if (!doc) return;
  showHint(view, reload ? tx("Reloading the Cargo workspace…") : tx("Rebuilding build scripts and proc macros…"), {
    pending: true,
    timeout: null,
  });
  try {
    const served = await lspRequest(() => commands.lspRustWorkspaceCommand(nextRequestId(), doc.doc, reload));
    if (!served) return notServed(view);
    showHint(view, reload ? tx("Cargo workspace reloaded") : tx("Build scripts and proc macros rebuilt"));
  } catch (e) {
    reportLspError(view, e, true);
  }
}

/**
 * The transaction applying `edits` (computed on `view`'s current text) with the caret at
 * `caret`, or the edits' own selection mapping when there is none.
 */
export function editTransaction(
  view: EditorView,
  edits: readonly TextEdit[],
  caret: ItemEdits["caret"],
): TransactionSpec {
  const doc = view.state.doc;
  const changes = view.state.changes(textEditsToChanges(doc, edits));
  const spec: TransactionSpec = { changes, scrollIntoView: true, userEvent: "move.line" };
  const target = caret ? edits[caret.edit] : undefined;
  if (caret && target) {
    const at = changes.mapPos(rangeToOffsets(doc, target.range).from, -1) + caret.offset;
    spec.selection = EditorSelection.cursor(Math.min(at, changes.newLength));
  }
  return spec;
}

/**
 * Move Statement Up/Down in a Rust file: rust-analyzer moves the whole item (function, impl,
 * match arm, field…). False when it does not serve the file, fails or has nothing to move
 * there, so the caller falls back to the editor's own move. An answer for text that has
 * changed since is dropped (true: nothing more to do).
 */
export async function rustMoveItem(view: EditorView, up: boolean): Promise<boolean> {
  const doc = docOf(view);
  if (doc?.language !== "rust") return false;
  const text = view.state.doc;
  const sel = view.state.selection.main;
  try {
    const range = offsetsToRange(text, sel.from, sel.to);
    const result = await lspRequest(() => commands.lspRustMoveItem(nextRequestId(), doc.doc, range, up));
    if (view.state.doc !== text) return true;
    if (!result || result.edits.length === 0) return false;
    view.dispatch(editTransaction(view, result.edits, result.caret));
    return true;
  } catch {
    return view.state.doc !== text;
  }
}

/**
 * Join Lines in a Rust file: rust-analyzer joins as Rust reads (merging `use` trees, dropping
 * a block's braces or a trailing comma). False when it does not serve the file or fails, so
 * the caller falls back to the editor's own Join Lines. An answer for text that has changed
 * since is dropped (true: nothing more to do).
 */
export async function rustJoinLines(view: EditorView): Promise<boolean> {
  const doc = docOf(view);
  if (doc?.language !== "rust") return false;
  const text = view.state.doc;
  const ranges = view.state.selection.ranges.map((r) => offsetsToRange(text, r.from, r.to));
  try {
    const edits = await lspRequest(() => commands.lspRustJoinLines(nextRequestId(), doc.doc, ranges));
    if (view.state.doc !== text) return true;
    if (!edits) return false;
    if (edits.length > 0) view.dispatch({ changes: textEditsToChanges(text, edits), userEvent: "input.joinLines" });
    return true;
  } catch {
    return view.state.doc !== text;
  }
}

/** Shows rust-analyzer's recursive expansion of the macro call at the caret. */
export async function showRustMacroExpansion(view: EditorView) {
  const doc = docOf(view);
  if (!doc) return;
  const pos = view.state.selection.main.head;
  try {
    const found = await lspRequest(() =>
      commands.lspRustExpandMacro(nextRequestId(), doc.doc, offsetToPos(view.state.doc, pos)),
    );
    if (!found) return notServed(view);
    openPopup({
      kind: "doc",
      anchor: caretAnchor(view, pos),
      entries: [
        {
          markup: { kind: "markdown", value: `\`${found.name}\`\n\n\`\`\`rust\n${found.expansion}\n\`\`\`` },
          language: "Rust",
        },
      ],
      index: 0,
      themeClasses: view.themeClasses,
    });
  } catch (e) {
    reportLspError(view, e, true);
  }
}
