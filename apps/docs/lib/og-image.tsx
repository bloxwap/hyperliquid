import { readFile } from "node:fs/promises";
import { join } from "node:path";
import { readOgFont } from "@bloxwap/hig/og-fonts/node";
import { tokens } from "@bloxwap/hig/tokens";
import { ImageResponse } from "next/og";
import sharp from "sharp";
import { socialImageSize } from "./social";

// The glass artwork and wordmark are baked once. Each route supplies its own copy at build time.
const assets = Promise.all([
  readOgFont("BloxwapSans-Bold.ttf"),
  readOgFont("BloxwapSans-Black.ttf"),
  readFile(join(process.cwd(), "assets", "og", "glass.jpg")).then(
    (bytes) => `data:image/jpeg;base64,${bytes.toString("base64")}`,
  ),
]);

function clamp(text: string, max: number) {
  const points = [...text.trim()];
  return points.length > max
    ? `${points
        .slice(0, max - 1)
        .join("")
        .trimEnd()}…`
    : text.trim();
}

export async function createSocialImage(options: {
  title: string;
  description: string;
  category: string;
  home?: boolean;
}): Promise<Response> {
  const [bold, black, image] = await assets;
  const title = options.home ? "Hyperliquid SDK" : clamp(options.title, 66);
  const split = title.indexOf(" SDK");
  const accent = "#36fdaa";
  const longest = Math.max(...title.split(/\s+/).map((word) => word.length));
  const size = Math.min(
    title.length <= 14 ? 108 : title.length <= 33 ? 81 : title.length <= 46 ? 68 : 57,
    Math.max(42, Math.floor(1040 / longest)),
  );
  const description = clamp(options.description, 130);
  const rendered = new ImageResponse(
    <div
      style={{
        display: "flex",
        width: "100%",
        height: "100%",
        color: tokens.colors.text.srgb,
        fontFamily: "Bloxwap Sans",
        background: tokens.colors.background.srgb,
      }}
    >
      {/* biome-ignore lint/performance/noImgElement: ImageResponse renders a PNG without the Next image optimizer. */}
      <img alt="" src={image} width={1200} height={630} style={{ position: "absolute", top: 0, left: 0 }} />
      <div
        style={{
          display: "flex",
          flexDirection: "column",
          position: "absolute",
          top: 128,
          left: 60,
          width: 598,
          height: 460,
          justifyContent: "center",
        }}
      >
        {!options.home && (
          <div style={{ color: accent, fontSize: 23, fontWeight: 700, letterSpacing: 2, marginBottom: 18 }}>
            {options.category.toUpperCase()}
          </div>
        )}
        {options.home && split > 0 ? (
          <div
            style={{
              display: "flex",
              flexDirection: "column",
              fontSize: 96,
              letterSpacing: -1.5,
              lineHeight: 1.05,
              fontWeight: 700,
            }}
          >
            <span>{title.slice(0, split)}</span>
            <span style={{ color: accent }}>{title.slice(split).trim()}</span>
          </div>
        ) : (
          <div
            style={{
              fontSize: size,
              lineHeight: 1.04,
              letterSpacing: -1.5,
              fontWeight: 900,
              lineClamp: 3,
              wordBreak: "break-word",
            }}
          >
            {title}
          </div>
        )}
        <div style={{ marginTop: 24, color: "#c5c6c8", fontSize: 28, fontWeight: 700, lineHeight: 1.24, lineClamp: 4 }}>
          {description}
        </div>
      </div>
    </div>,
    {
      ...socialImageSize,
      fonts: [
        { name: "Bloxwap Sans", data: bold, weight: 700 },
        { name: "Bloxwap Sans", data: black, weight: 900 },
      ],
    },
  );
  const raw = Buffer.from(await rendered.arrayBuffer());
  // The full-bleed JPEG background makes every pixel opaque; drop the unused alpha channel and
  // re-encode losslessly (palette: false preserves 100% bit-identical RGB pixels).
  const optimized = await sharp(raw)
    .removeAlpha()
    .png({ compressionLevel: 9, adaptiveFiltering: true, palette: false })
    .toBuffer();
  return new Response(new Uint8Array(optimized), {
    headers: { "content-type": "image/png" },
  });
}
