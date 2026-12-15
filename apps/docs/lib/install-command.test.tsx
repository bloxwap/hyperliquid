import { describe, expect, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";
import { InstallCommand } from "../components/install-command";

describe("InstallCommand markup", () => {
  test("renders compact segmented mono tablist, full-pill command bar, sr-only status, and platforms caption", () => {
    const html = renderToStaticMarkup(<InstallCommand />);
    expect(html).toContain('class="package-install"');
    expect(html).toContain('class="seg seg--mono" role="tablist" aria-label="Package manager"');
    expect(html).toContain('role="tab"');
    expect(html).toContain('aria-selected="true"');
    expect(html).toContain('tabindex="0">bun</button>');
    expect(html).toContain('tabindex="-1">npm</button>');
    expect(html).toContain('tabindex="-1">pnpm</button>');
    expect(html).toContain('tabindex="-1">yarn</button>');
    expect(html).toContain('tabindex="-1">cargo</button>');
    expect(html).toContain('class="install-command" role="tabpanel"');
    expect(html).toContain('<span class="install-prompt" aria-hidden="true">$</span>');
    expect(html).toContain("<code>bun add @bloxwap/hyperliquid</code>");
    expect(html).toContain('class="hig-sr-only" role="status"');
    expect(html).toContain('<p class="install-platforms">Bun · Node.js · Browsers · React Native · Rust</p>');
    expect(html).not.toContain("install-tabs");
    expect(html).not.toContain("copy-feedback");
  });
});
