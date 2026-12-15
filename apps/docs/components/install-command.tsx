"use client";

import { useId, useState } from "react";
import { CopyButton } from "./copy-button";

export const PACKAGE = "@bloxwap/hyperliquid";
export const RUST_CRATE = "bloxwap-hyperliquid";

const managers = [
  { name: "bun", command: `bun add ${PACKAGE}` },
  { name: "npm", command: `npm install ${PACKAGE}` },
  { name: "pnpm", command: `pnpm add ${PACKAGE}` },
  { name: "yarn", command: `yarn add ${PACKAGE}` },
  { name: "cargo", command: `cargo add ${RUST_CRATE}` },
];

/** Package-manager tabs and a copyable install command (matching the font/sfx landing pages). */
export function InstallCommand() {
  const id = useId();
  const [selected, setSelected] = useState(0);
  const { command } = managers[selected]!;

  return (
    <div className="package-install" dir="ltr">
      <div className="seg seg--mono" role="tablist" aria-label="Package manager">
        {managers.map(({ name }, index) => (
          <button
            key={name}
            type="button"
            role="tab"
            id={`${id}-tab-${index}`}
            aria-controls={`${id}-command`}
            aria-selected={selected === index}
            tabIndex={selected === index ? 0 : -1}
            onClick={() => setSelected(index)}
            onKeyDown={(event) => {
              let next: number;
              if (event.key === "ArrowRight") next = (index + 1) % managers.length;
              else if (event.key === "ArrowLeft") next = (index + managers.length - 1) % managers.length;
              else if (event.key === "Home") next = 0;
              else if (event.key === "End") next = managers.length - 1;
              else return;
              event.preventDefault();
              setSelected(next);
              document.getElementById(`${id}-tab-${next}`)?.focus();
            }}
          >
            {name}
          </button>
        ))}
      </div>
      <div
        className="install-command"
        role="tabpanel"
        id={`${id}-command`}
        aria-labelledby={`${id}-tab-${selected}`}
        // biome-ignore lint/a11y/noNoninteractiveTabindex: WAI-ARIA tabpanel is focusable so keyboard users can step from the active tab into the command.
        tabIndex={0}
      >
        <span className="install-prompt" aria-hidden="true">
          $
        </span>
        <code>{command}</code>
        <CopyButton text={command} label="Copy install command" />
      </div>
      <p className="install-platforms">Bun · Node.js · Browsers · React Native · Rust</p>
    </div>
  );
}
