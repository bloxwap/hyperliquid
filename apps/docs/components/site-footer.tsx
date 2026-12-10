import Image from "next/image";

const basePath = process.env.NEXT_PUBLIC_BASE_PATH ?? "";

// Mirrors the footer on bloxwap.com, with its on-site links made absolute.
const columns = [
  {
    title: "Product",
    links: [
      { label: "Home", href: "https://bloxwap.com" },
      { label: "Web", href: "https://bloxwap.app" },
      { label: "Pro", href: "https://bloxwap.pro" },
      { label: "App", href: "https://bloxwap.com/#app" },
    ],
  },
  {
    title: "Social",
    links: [
      { label: "X", href: "https://x.com/bloxwap" },
      { label: "Telegram", href: "https://t.me/bloxwap" },
      { label: "Discord", href: "https://discord.com/invite/cEfkcg6JHT" },
      { label: "Reddit", href: "https://www.reddit.com/r/Bloxwap/" },
    ],
  },
  {
    title: "Company",
    links: [
      { label: "Blog", href: "https://bloxwap.com/blog" },
      { label: "Docs", href: "https://bloxwap.com/docs" },
      { label: "GitHub", href: "https://github.com/bloxwap" },
      { label: "Contact", href: "mailto:support@bloxwap.com" },
    ],
  },
];

export function SiteFooter() {
  return (
    <footer className="site-footer">
      <div className="footer-grid">
        <div className="footer-brand">
          <a className="footer-lockup" href="https://bloxwap.com" aria-label="Bloxwap">
            {/* Supplied Bloxwap artwork (brand/marks); the marks are never redrawn. */}
            <Image
              src={`${basePath}/logos/bloxwap-icon-green.svg`}
              alt=""
              width={36}
              height={36}
              loading="lazy"
              decoding="async"
              className="footer-icon"
            />
            <Image
              src={`${basePath}/logos/bloxwap-wordmark-white-greenx.svg`}
              alt=""
              width={117}
              height={32}
              loading="lazy"
              decoding="async"
              className="footer-wordmark"
            />
          </a>
          <p>The easiest way to trade.</p>
        </div>
        {columns.map((column) => (
          <nav key={column.title} className="footer-col" aria-label={column.title}>
            <h2>{column.title}</h2>
            {column.links.map((link) => (
              <a key={link.label} href={link.href}>
                {link.label}
              </a>
            ))}
          </nav>
        ))}
      </div>
      <div className="footer-base">
        <span>&copy; {new Date().getFullYear()} Bloxwap, Inc.</span>
        <nav className="footer-legal" aria-label="Legal">
          <a href="https://bloxwap.com/docs/terms">Terms</a>
          <span aria-hidden="true">&bull;</span>
          <a href="https://bloxwap.github.io/privacy/">Privacy</a>
          <span aria-hidden="true">&bull;</span>
          <a href={`${basePath}/llms.txt`}>llms.txt</a>
        </nav>
      </div>
    </footer>
  );
}
