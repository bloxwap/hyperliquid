import { describe, expect, test } from "bun:test";
import { remarkStripLeadingH1 } from "./remark-strip-h1";

type Node = { type: string; depth?: number; value?: string; children?: Node[] };
const heading = (depth: number, value: string): Node => ({
  type: "heading",
  depth,
  children: [{ type: "text", value }],
});
const paragraph = (value: string): Node => ({ type: "paragraph", children: [{ type: "text", value }] });

function run(children: Node[]): Node[] {
  const tree: Node = { type: "root", children: structuredClone(children) };
  remarkStripLeadingH1()(tree as never);
  return tree.children ?? [];
}

describe("remarkStripLeadingH1", () => {
  test("removes a leading depth-1 heading", () => {
    const result = run([heading(1, "Clients"), paragraph("Intro"), heading(2, "Info endpoint")]);
    expect(result).toEqual([paragraph("Intro"), heading(2, "Info endpoint")]);
  });

  test("skips leading metadata nodes before removing the first heading", () => {
    const yaml: Node = { type: "yaml", value: "title: Clients" };
    const result = run([yaml, heading(1, "Clients"), paragraph("Intro")]);
    expect(result).toEqual([yaml, paragraph("Intro")]);
  });

  test("preserves documents starting with depth-2 headings or paragraphs", () => {
    const nodes = [paragraph("Intro"), heading(1, "Later heading"), heading(2, "Section")];
    expect(run(nodes)).toEqual(nodes);
  });
});
