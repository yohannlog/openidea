import { describe, expect, it } from "vitest";
import { EditorState } from "@codemirror/state";
import { EditorView } from "@codemirror/view";
import { editTransaction } from "./rustCommands";

const pos = (line: number, col: number) => ({ line, col });
const range = (l1: number, c1: number, l2: number, c2: number) => ({ start: pos(l1, c1), end: pos(l2, c2) });

function viewOf(text: string, caret = 0) {
  return new EditorView({ state: EditorState.create({ doc: text, selection: { anchor: caret } }) });
}

describe("Move Item in Rust", () => {
  it("swaps the items and puts the caret where rust-analyzer's tab stop was", () => {
    const view = viewOf("fn a() {}\nfn b() {}\n", 10);
    // rust-analyzer replaces both items; the moved one (b) carries the caret.
    view.dispatch(
      editTransaction(
        view,
        [
          { range: range(0, 0, 0, 9), new_text: "fn b() {}" },
          { range: range(1, 0, 1, 9), new_text: "fn a() {}" },
        ],
        { edit: 0, offset: 3 },
      ),
    );
    expect(view.state.doc.toString()).toBe("fn b() {}\nfn a() {}\n");
    expect(view.state.selection.main.head).toBe(3);
  });

  it("keeps the caret on the moved item when an earlier edit changes the length", () => {
    const view = viewOf("x\nfn long_name() {}\nfn c() {}\n");
    view.dispatch(
      editTransaction(
        view,
        [
          { range: range(0, 0, 0, 1), new_text: "xyz" },
          { range: range(2, 0, 2, 9), new_text: "fn d() {}" },
        ],
        { edit: 1, offset: 0 },
      ),
    );
    expect(view.state.doc.toString()).toBe("xyz\nfn long_name() {}\nfn d() {}\n");
    expect(view.state.selection.main.head).toBe("xyz\nfn long_name() {}\n".length);
  });

  it("maps the selection itself when there is no tab stop", () => {
    const view = viewOf("fn a() {}\n", 9);
    view.dispatch(editTransaction(view, [{ range: range(0, 0, 0, 0), new_text: "// x\n" }], null));
    expect(view.state.selection.main.head).toBe(14);
  });
});
