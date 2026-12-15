import { ArrowDown, ArrowRight } from "lucide-react";
import Link from "next/link";
import { CopyButton } from "@/components/copy-button";
import { HomeLayout } from "@/components/home-layout";
import { InstallCommand } from "@/components/install-command";
import { MarketPlayground } from "@/components/market-playground";
import { SiteFooter } from "@/components/site-footer";
import { homeStructuredData, jsonLdScript } from "@/lib/agent";

const jsonLd = homeStructuredData();

const features = [
  {
    number: "01",
    title: "Connect",
    description: "One transport. Every endpoint. Read market data over HTTP or WebSocket.",
    href: "/docs/transports/",
  },
  {
    number: "02",
    title: "Trade",
    description: "Place orders, manage accounts, and sign actions with your preferred wallet.",
    href: "/docs/clients/#exchange-endpoint",
  },
  {
    number: "03",
    title: "Subscribe",
    description: "Stream market and account updates with automatic reconnection.",
    href: "/docs/clients/#websocket-subscriptions",
  },
];

/** The hero snippet as plain text, for the copy button; the markup below renders the same code. */
const MARKET_DATA_SNIPPET = `import { HttpTransport, InfoClient } from "@bloxwap/hyperliquid";

// Connect to Hyperliquid
const client = new InfoClient({
  transport: new HttpTransport(),
});

// Read every market's mid price
const mids = await client.allMids();
`;

export default function Home() {
  return (
    <HomeLayout>
      <main id="main-content" className="landing" tabIndex={-1}>
        {/* biome-ignore lint/security/noDangerouslySetInnerHtml: Static JSON-LD is escaped by jsonLdScript before embedding in HTML. */}
        <script type="application/ld+json" dangerouslySetInnerHTML={{ __html: jsonLdScript(jsonLd) }} />
        <div className="hero">
          <div className="hero-copy">
            <p className="eyebrow">
              <span /> THE HYPERLIQUID TYPESCRIPT &amp; RUST SDK
            </p>
            <h1>
              Build on
              <br />
              <span>Hyperliquid.</span>
            </h1>
            <p className="hero-description">
              From your first market query to a live trading system. A fast, fully typed SDK for TypeScript, JavaScript,
              and native Rust.
            </p>
            <div className="hero-actions">
              <a className="hig-button hero-action" data-intent="primary" href="#playground">
                Try the playground <ArrowDown size={16} aria-hidden />
              </a>
              <Link className="hig-button hero-action" data-intent="secondary" href="/docs/">
                Get started <ArrowRight className="rtl-flip" size={16} aria-hidden />
              </Link>
            </div>
            <InstallCommand />
          </div>
          <section className="code-window" aria-label="Market data code example" dir="ltr">
            <div className="code-toolbar">
              <div className="window-dots">
                <i />
                <i />
                <i />
              </div>
              <span>market-data.ts</span>
              <div className="code-actions">
                <span className="code-language">TS</span>
                <CopyButton text={MARKET_DATA_SNIPPET} label="Copy code" className="code-copy" />
              </div>
            </div>
            <pre>
              <code>
                <span className="syntax-keyword">import</span> {"{ HttpTransport, InfoClient }"}
                <br />
                <span className="syntax-keyword">from</span>{" "}
                <span className="syntax-string">"@bloxwap/hyperliquid"</span>
                ;<br />
                <br />
                <span className="syntax-muted">{"// Connect to Hyperliquid"}</span>
                <br />
                <span className="syntax-keyword">const</span> client = <span className="syntax-keyword">new</span>{" "}
                <span className="syntax-type">InfoClient</span>({"{"}
                <br />
                {"  "}transport: <span className="syntax-keyword">new</span>{" "}
                <span className="syntax-type">HttpTransport</span>(),
                <br />
                {"}"});
                <br />
                <br />
                <span className="syntax-muted">{"// Read every market's mid price"}</span>
                <br />
                <span className="syntax-keyword">const</span> mids = <span className="syntax-keyword">await</span>{" "}
                client.
                <span className="syntax-type">allMids</span>();
              </code>
            </pre>
            <div className="code-status">
              <span /> Typed from request to response
            </div>
          </section>
        </div>
        <section id="playground" className="playground-section" aria-labelledby="playground-title">
          <div className="section-intro">
            <p className="eyebrow">
              <span /> LIVE · HYPERLIQUID MAINNET
            </p>
            <h2 id="playground-title">Market data playground</h2>
            <p>Pick an asset and a feed to stream real market data over a WebSocket. The code updates as you go.</p>
          </div>
          <MarketPlayground />
        </section>
        <div className="feature-grid">
          {features.map((feature) => (
            <Link key={feature.number} href={feature.href} className="feature-card">
              <span className="feature-number">{feature.number}</span>
              <h2>
                {feature.title}
                <ArrowRight className="rtl-flip" size={18} aria-hidden />
              </h2>
              <p>{feature.description}</p>
            </Link>
          ))}
        </div>
      </main>
      <SiteFooter />
    </HomeLayout>
  );
}
