import { expect, type Locator, test } from "@playwright/test";

async function expectTarget(locator: Locator, size = 44) {
  await expect(locator).toBeVisible();
  await expect(async () => {
    const box = await locator.boundingBox();
    expect(box).not.toBeNull();
    expect(box?.width).toBeGreaterThanOrEqual(size);
    expect(box?.height).toBeGreaterThanOrEqual(size);
  }).toPass();
}

test("static shell, keyboard install and copy success/failure", async ({ page }) => {
  const errors: string[] = [];
  page.on("pageerror", (error) => errors.push(error.message));
  await page.addInitScript(() => {
    Object.defineProperty(navigator, "clipboard", {
      value: {
        writeText: async (text: string) => {
          (window as unknown as { copied: string }).copied = text;
        },
      },
      configurable: true,
    });
  });
  await page.goto("/hyperliquid/");
  await expect(page.locator("[data-hig-motion]")).toHaveAttribute("data-hig-density", "comfortable");
  await expect(page.getByRole("region", { name: "Market data code example" })).toHaveAttribute("dir", "ltr");
  await expect(page.getByRole("region", { name: "Playground code and live output" })).toHaveAttribute("dir", "ltr");
  await expect(page.locator(".package-install")).toHaveAttribute("dir", "ltr");
  // HIG package CSS is applied: fine pointers get 44px targets and copy actions retain their 48px target.
  const primary = page.locator(".hero-action[data-intent=primary]");
  await expect(primary).toHaveClass(/hig-button/);
  expect(await primary.evaluate((element) => getComputedStyle(element).minHeight)).toBe("44px");
  await expectTarget(primary);
  await expectTarget(page.locator("[data-search-full]"));
  await expectTarget(page.locator("#nd-nav a[aria-label=GitHub]"));
  const bun = page.getByRole("tab", { name: "bun", exact: true });
  const npm = page.getByRole("tab", { name: "npm", exact: true });
  await expect(bun).toHaveAttribute("aria-selected", "true");
  await expectTarget(bun);
  await bun.focus();
  await page.keyboard.press("ArrowRight");
  await expect(npm).toBeFocused();
  await expect(npm).toHaveAttribute("aria-selected", "true");
  const copyInstall = page.getByRole("button", { name: "Copy install command" });
  await expectTarget(copyInstall, 48);
  await copyInstall.click();
  await expect(page.locator(".install-command [role=status]")).toHaveText("Copied");
  expect(await page.evaluate(() => (window as unknown as { copied: string }).copied)).toBe(
    "npm install @bloxwap/hyperliquid",
  );
  await page.evaluate(() => {
    navigator.clipboard.writeText = async () => {
      throw new Error("Denied");
    };
  });
  await page.getByRole("tab", { name: "yarn", exact: true }).click();
  await page.getByRole("button", { name: "Copy install command" }).click();
  await expect(page.locator(".install-command [role=status]")).toContainText("Copy failed");
  expect(await page.locator(".hero-description").evaluate((element) => getComputedStyle(element).animationName)).toBe(
    "none",
  );
  await expectTarget(page.locator(".footer-col a").first());
  await expect(async () => {
    const footer = await page.locator(".site-footer").boundingBox();
    const playground = await page.locator(".playground-section").boundingBox();
    expect(footer).not.toBeNull();
    expect(playground).not.toBeNull();
    expect(footer!.y).toBeGreaterThan(playground!.y + playground!.height);
  }).toPass();
  expect(errors).toEqual([]);
});

test("docs navigation and code copy use shared target sizes", async ({ page }) => {
  await page.goto("/hyperliquid/docs/clients/");
  await expectTarget(page.locator("#nd-sidebar [data-search-full]"));
  await expectTarget(page.locator("#nd-sidebar a").first());
  await expectTarget(page.locator(".docs-app-link"));
  await expectTarget(page.getByRole("button", { name: "Copy Text" }).first());
  await expectTarget(page.locator(".edit-link"));
});

test("coarse pointers get 48px navigation and install targets", async ({ browser }) => {
  const context = await browser.newContext({
    baseURL: test.info().project.use.baseURL,
    viewport: { width: 390, height: 844 },
    hasTouch: true,
    isMobile: true,
    reducedMotion: "reduce",
  });
  try {
    const page = await context.newPage();
    await page.goto("/hyperliquid/");
    await expectTarget(page.locator(".hero-action[data-intent=primary]"), 48);
    await expectTarget(page.getByRole("tab", { name: "bun", exact: true }), 48);
    await expectTarget(page.getByRole("button", { name: "Copy install command" }), 48);
    await expectTarget(page.getByRole("button", { name: "Open Search" }), 48);
    await expectTarget(page.getByRole("button", { name: "Toggle Menu" }), 48);
    await page.getByRole("button", { name: "Open Search" }).click();
    const dialog = page.getByRole("dialog");
    await dialog.locator("input").fill("transport");
    await expectTarget(dialog.getByRole("button", { name: "Close Search" }), 48);
    await expectTarget(dialog.getByRole("option").first(), 48);
    await page.keyboard.press("Escape");
    await expectTarget(page.locator(".footer-col a").first(), 48);
    await page.goto("/hyperliquid/docs/clients/");
    await expectTarget(page.locator("#nd-subnav").getByRole("button", { name: "Open Sidebar" }), 48);
    await expectTarget(page.locator("[data-toc-popover-trigger]"), 48);
  } finally {
    await context.close();
  }
});

test("forced colors preserve selected control outlines", async ({ page }) => {
  await page.emulateMedia({ forcedColors: "active" });
  await page.goto("/hyperliquid/");
  await expect(page.getByRole("tab", { name: "bun", exact: true })).toHaveCSS("outline-style", "solid");
  await expect(page.getByRole("button", { name: "Off", exact: true })).toHaveCSS("outline-style", "solid");
});

test("home keeps 320px and 390px layouts contained at 200% text", async ({ page }) => {
  for (const width of [320, 390]) {
    await page.setViewportSize({ width, height: 844 });
    await page.goto("/hyperliquid/");
    expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
    const initialHeroSize = await page
      .locator(".hero h1")
      .evaluate((element) => parseFloat(getComputedStyle(element).fontSize));
    await page.evaluate(() => {
      document.documentElement.style.fontSize = "32px";
    });
    const enlargedHeroSize = await page
      .locator(".hero h1")
      .evaluate((element) => parseFloat(getComputedStyle(element).fontSize));
    expect(enlargedHeroSize).toBeGreaterThan(initialHeroSize);
    expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
    await expect(async () => {
      const brand = await page.locator(".brand-lockup").boundingBox();
      const search = await page.getByRole("button", { name: "Open Search" }).boundingBox();
      expect(brand).not.toBeNull();
      expect(search).not.toBeNull();
      expect(brand!.x + brand!.width).toBeLessThanOrEqual(search!.x);
    }).toPass();
    expect(
      await page
        .locator(".code-toolbar")
        .evaluateAll((elements) => elements.every((element) => element.scrollWidth <= element.clientWidth)),
    ).toBe(true);
  }
});

test("search Enter activates only the focused close or suggestion control", async ({ page }) => {
  await page.goto("/hyperliquid/docs/clients/");
  await page.keyboard.press("Control+k");
  const dialog = page.getByRole("dialog");
  const input = dialog.locator("input");
  await input.fill("transport");
  await expect(dialog.getByRole("option").first()).toBeVisible();
  const close = dialog.getByRole("button", { name: "Close Search" });
  await close.focus();
  await page.keyboard.press("Enter");
  await expect(dialog).toBeHidden();
  await expect(page).toHaveURL(/\/docs\/clients\/$/);

  await page.keyboard.press("Control+k");
  await input.fill("zzzzdoesnotexistzzzz");
  await expect(page.getByRole("heading", { name: "No matches" })).toBeVisible();
  await expect(page.getByText("Try a method name", { exact: false })).toBeVisible();
  const suggestion = dialog.getByRole("link", { name: "Connect", exact: true });
  await suggestion.focus();
  await page.keyboard.press("Enter");
  await expect(dialog).toBeHidden();
  await expect(page).toHaveURL(/\/docs\/transports\/$/);
});

test("market SDK subscription, payload, asset change and off", async ({ page }) => {
  await page.routeWebSocket("wss://api.hyperliquid.xyz/ws", (socket) => {
    const interval = setInterval(
      () => socket.send(JSON.stringify({ channel: "allMids", data: { mids: { BTC: "65000", SOL: "150" } } })),
      250,
    );
    socket.onClose(() => clearInterval(interval));
    socket.onMessage((raw) => {
      const message = JSON.parse(String(raw));
      if (message.method === "unsubscribe")
        socket.send(JSON.stringify({ channel: "subscriptionResponse", data: message }));
      if (message.method === "subscribe") {
        socket.send(JSON.stringify({ channel: "subscriptionResponse", data: message }));
        socket.send(JSON.stringify({ channel: "allMids", data: { mids: { BTC: "65000", SOL: "150" } } }));
      }
    });
  });
  await page.goto("/hyperliquid/");
  await expect(page.locator(".playground-status")).toHaveAttribute("data-status", "off");
  await page.getByRole("button", { name: "Mid price", exact: true }).click();
  await expect(page.locator(".playground-status")).toHaveAttribute("data-status", "live");
  await expect(page.locator(".playground-json")).toContainText("65000");
  await expect(page.locator(".playground-json")).toHaveAttribute("dir", "ltr");
  await page.getByRole("button", { name: "Solana", exact: true }).click();
  await expect(page.locator(".playground-json")).toContainText("150");
  await page.getByRole("button", { name: "Off", exact: true }).click();
  await expect(page.locator(".playground-status")).toHaveAttribute("data-status", "off");
});

test("mobile navigation, large text and RTL reflow", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto("/hyperliquid/docs/clients/");
  await expectTarget(page.locator("#nd-subnav").getByRole("button", { name: "Open Sidebar" }));
  await page.getByRole("button", { name: "Open Sidebar" }).click();
  await expect(page.getByRole("link", { name: "Connect to Hyperliquid", exact: true }).last()).toBeVisible();
  await page.getByRole("link", { name: "Connect to Hyperliquid", exact: true }).last().click();
  await expect(page).toHaveURL(/\/docs\/transports\//);
  await page.evaluate(() => {
    document.documentElement.dir = "rtl";
    document.documentElement.style.fontSize = "32px";
  });
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(true);
});

test("market loading, server rejection and retry", async ({ page }) => {
  let subscriptions = 0;
  let rejectSubscription = () => {};
  await page.routeWebSocket("wss://api.hyperliquid.xyz/ws", (socket) => {
    socket.onMessage((raw) => {
      const message = JSON.parse(String(raw));
      if (message.method !== "subscribe") return;
      subscriptions++;
      if (subscriptions === 1) {
        rejectSubscription = () =>
          socket.send(
            JSON.stringify({ channel: "error", data: `Invalid subscription ${JSON.stringify(message.subscription)}` }),
          );
      } else {
        socket.send(JSON.stringify({ channel: "subscriptionResponse", data: message }));
        socket.send(JSON.stringify({ channel: "allMids", data: { mids: { BTC: "65000" } } }));
      }
    });
  });
  await page.goto("/hyperliquid/");
  await page.getByRole("button", { name: "Mid price", exact: true }).click();
  await expect(page.locator(".playground-status")).toHaveAttribute("data-status", /connecting|reconnecting|waiting/);
  await expect.poll(() => subscriptions).toBe(1);
  rejectSubscription();
  await expect(page.locator(".playground-status")).toHaveAttribute("data-status", "error");
  await page.getByRole("button", { name: "Retry", exact: true }).click();
  await expect(page.locator(".playground-status")).toHaveAttribute("data-status", "live");
});

test("search loading and offline errors preserve combobox references and status", async ({ page }) => {
  let releaseSearch = () => {};
  const gate = new Promise<void>((resolve) => {
    releaseSearch = resolve;
  });
  await page.route("**/search-index.json", async (route) => {
    await gate;
    await route.abort();
  });
  try {
    await page.goto("/hyperliquid/docs/clients/");
    await page.keyboard.press("Control+k");
    const dialog = page.getByRole("dialog");
    const input = dialog.locator("input");
    await input.fill("transport");
    await expect(input).toHaveAttribute("aria-busy", "true");
    releaseSearch();
    await expect(page.locator(".search-error")).toContainText("Search unavailable");
    await expect(dialog.locator('.search-list > p[role="status"]')).toHaveText(/Search failed/);
    await expect(input).toHaveAttribute("aria-controls", "fd-search-list");
    await expect(dialog.locator("#fd-search-list")).toHaveCount(1);
    await expect(input).toHaveAttribute("aria-expanded", "false");
    expect(await input.getAttribute("aria-activedescendant")).toBeNull();
  } finally {
    releaseSearch();
  }
});

test("GitHub alerts render as HIG callouts", async ({ page }) => {
  await page.goto("/hyperliquid/docs/utilities/");
  const callouts = page.locator(".docs-callout .hig-surface");
  await expect(callouts.first()).toBeVisible();
  expect(await callouts.count()).toBeGreaterThanOrEqual(4);
  await expect(page.locator('.docs-callout[data-type="note"] [data-severity="note"]').first()).toContainText("Note");
  await expect(page.locator('.docs-callout[data-type="warning"] [data-severity="warning"]').first()).toContainText(
    "Warning",
  );
  // Static callouts are not live regions, and the GitHub marker text never leaks into the page.
  expect(await page.locator(".docs-callout [role]").count()).toBe(0);
  await expect(page.locator("#nd-page")).not.toContainText("[!NOTE]");
});

test("playground controls are keyboard operable and its code copies", async ({ page }) => {
  await page.addInitScript(() => {
    Object.defineProperty(navigator, "clipboard", {
      value: {
        writeText: async (text: string) => {
          (window as unknown as { copied: string }).copied = text;
        },
      },
      configurable: true,
    });
  });
  await page.goto("/hyperliquid/");
  const ethereum = page.getByRole("button", { name: "Ethereum", exact: true });
  await ethereum.focus();
  await page.keyboard.press("Space");
  await expect(ethereum).toHaveAttribute("aria-pressed", "true");
  await expect(ethereum).toHaveAttribute("data-intent", "primary");
  await page.keyboard.press("Tab");
  await expect(page.getByRole("button", { name: "Off", exact: true })).toBeFocused();
  await page.keyboard.press("Shift+Tab");
  await expect(ethereum).toBeFocused();
  await page.getByRole("button", { name: "Copy playground code" }).click();
  await expect
    .poll(() => page.evaluate(() => (window as unknown as { copied?: string }).copied ?? ""))
    .toContain("Explore live Hyperliquid market data");
  const code = page.locator(".playground-code-viewport pre");
  await code.focus();
  await page.keyboard.press("Tab");
  await page.keyboard.press("Shift+Tab");
  await expect(code).toBeFocused();
  await expect(code).toHaveCSS("outline-offset", "-3px");
});

test("search and market implementations load only after interaction", async ({ page }) => {
  const scripts: string[] = [];
  const pendingScripts: Promise<void>[] = [];
  let sockets = 0;
  page.on("response", (response) => {
    if (new URL(response.url()).pathname.endsWith(".js")) {
      pendingScripts.push(
        response.text().then((source) => {
          scripts.push(source);
        }),
      );
    }
  });
  await page.routeWebSocket("wss://api.hyperliquid.xyz/ws", (socket) => {
    sockets++;
    socket.onMessage((raw) => {
      const message = JSON.parse(String(raw));
      if (message.method === "subscribe") {
        socket.send(JSON.stringify({ channel: "subscriptionResponse", data: message }));
        socket.send(JSON.stringify({ channel: "allMids", data: { mids: { BTC: "65000" } } }));
      }
    });
  });
  await page.goto("/hyperliquid/");
  await page.waitForLoadState("load");
  await expect(page.locator(".playground-status")).toHaveAttribute("data-status", "off");
  await expect(page.locator("[data-search-full]")).toBeVisible();
  await Promise.all(pendingScripts);
  expect(scripts.some((source) => source.includes("search-index.json"))).toBe(false);
  expect(scripts.some((source) => source.includes("api.hyperliquid.xyz/ws"))).toBe(false);
  expect(sockets).toBe(0);

  await page.keyboard.press("Control+k");
  await page.getByRole("dialog").locator("input").fill("transport");
  await expect(page.getByRole("dialog").getByRole("option").first()).toBeVisible();
  await Promise.all(pendingScripts);
  expect(scripts.some((source) => source.includes("search-index.json"))).toBe(true);
  await page.keyboard.press("Escape");

  await page.getByRole("button", { name: "Mid price", exact: true }).click();
  await expect(page.locator(".playground-status")).toHaveAttribute("data-status", "live");
  await Promise.all(pendingScripts);
  expect(scripts.some((source) => source.includes("api.hyperliquid.xyz/ws"))).toBe(true);
  expect(sockets).toBe(1);
});

test("turning a feed off while its SDK chunk loads creates no socket", async ({ page }) => {
  let holdStream = false;
  let releaseStream = () => {};
  let streamRequested = () => {};
  let streamFulfilled = () => {};
  const gate = new Promise<void>((resolve) => {
    releaseStream = resolve;
  });
  const requested = new Promise<void>((resolve) => {
    streamRequested = resolve;
  });
  const fulfilled = new Promise<void>((resolve) => {
    streamFulfilled = resolve;
  });
  let sockets = 0;
  await page.routeWebSocket("wss://api.hyperliquid.xyz/ws", (socket) => {
    sockets++;
    socket.onMessage((raw) => {
      const message = JSON.parse(String(raw));
      if (message.method === "subscribe") {
        socket.send(JSON.stringify({ channel: "subscriptionResponse", data: message }));
      }
    });
  });
  await page.route("**/*.js", async (route) => {
    const response = await route.fetch();
    const isStreamChunk = holdStream && (await response.text()).includes("api.hyperliquid.xyz/ws");
    if (isStreamChunk) {
      streamRequested();
      await gate;
    }
    await route.fulfill({ response });
    if (isStreamChunk) streamFulfilled();
  });
  try {
    await page.goto("/hyperliquid/");
    await page.waitForLoadState("load");
    await expect(page.locator(".playground-status")).toHaveAttribute("data-status", "off");
    holdStream = true;
    await page.getByRole("button", { name: "Mid price", exact: true }).click();
    await requested;
    await page.getByRole("button", { name: "Off", exact: true }).click();
    await expect(page.locator(".playground-status")).toHaveAttribute("data-status", "off");
    holdStream = false;
    releaseStream();
    await fulfilled;
    await page.evaluate(() => new Promise<void>((resolve) => requestAnimationFrame(() => setTimeout(resolve, 0))));
    await expect(page.locator(".playground-status")).toHaveAttribute("data-status", "off");
    expect(sockets).toBe(0);

    // The cached module remains usable for a later, live effect.
    await page.getByRole("button", { name: "Trades", exact: true }).click();
    await expect.poll(() => sockets).toBe(1);
    await expect(page.locator(".playground-status")).toHaveAttribute("data-status", "waiting");
  } finally {
    releaseStream();
  }
});
