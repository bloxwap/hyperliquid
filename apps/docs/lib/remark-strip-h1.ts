// Documentation pages keep a leading `# H1` in Markdown so they remain readable on GitHub,
// while the website renders `<DocsTitle>` and `<DocsDescription>` from frontmatter. Stripping
// the leading depth-1 heading during MDX compilation prevents a duplicate `<h1>`, removes the
// hover anchor button from the page title, and keeps `<h1>` out of the table of contents.
type Node = { type: string; depth?: number; children?: Node[]; [key: string]: unknown };

export function remarkStripLeadingH1() {
  return (tree: Node) => {
    if (!tree.children) return;
    const index = tree.children.findIndex(
      (child) => child.type !== "yaml" && child.type !== "toml" && child.type !== "mdxjsEsm",
    );
    if (index !== -1 && tree.children[index]?.type === "heading" && tree.children[index]?.depth === 1) {
      tree.children.splice(index, 1);
    }
  };
}
