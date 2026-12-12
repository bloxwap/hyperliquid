/** Type-check against the relocated published package, rather than source aliases. */
import { ExchangeClient, HttpTransport } from "@bloxwap/hyperliquid";
import { allMids } from "@bloxwap/hyperliquid/api/info/allMids";
import { l2Book, type L2BookResponse } from "@bloxwap/hyperliquid/api/info/l2Book";
import { blockDetails, type BlockDetailsResponse } from "@bloxwap/hyperliquid/api/explorer/blockDetails";
import { allMids as allMidsChannel } from "@bloxwap/hyperliquid/api/subscription/allMids";
import { l2 as l2Channel, type L2Event } from "@bloxwap/hyperliquid/api/subscription/l2";
import { pac as pacChannel, type PacEvent } from "@bloxwap/hyperliquid/api/subscription/pac";
import { sac as sacChannel, type SacEvent } from "@bloxwap/hyperliquid/api/subscription/sac";
import { WebSocketTransport } from "@bloxwap/hyperliquid/transport/websocket";
import { buildOrder } from "@bloxwap/hyperliquid/actions/order";
import { executeAction, signAction, submitAction } from "@bloxwap/hyperliquid/actions/execution";
import { createOrderBatcher, type OrderOutcome } from "@bloxwap/hyperliquid/actions/orderBatcher";
import type { OrderSuccessResponse } from "@bloxwap/hyperliquid/api/exchange/order";
import type { ExchangeConfig } from "@bloxwap/hyperliquid/api/exchange";
// @ts-expect-error Private declaration paths remain closed by the published export map.
import type { ActionMetadata } from "@bloxwap/hyperliquid/actions/_canonical";
void ({} as ActionMetadata);

declare const config: ExchangeConfig;
const transport = new HttpTransport();
const mids: Record<string, string> = await allMids({ transport });
// @ts-expect-error Operation responses keep their specific type rather than widening.
const wrongMids: number = await allMids({ transport });
// @ts-expect-error Operation parameters are checked against the operation's own schema.
await allMids({ transport }, { dex: 1 });
const book: L2BookResponse = await l2Book({ transport }, { coin: "BTC" });
const block: BlockDetailsResponse = await blockDetails({ transport }, { height: 1 });
const subscription = await allMidsChannel({ transport: new WebSocketTransport() }, (event) => {
  const channelMids: Record<string, string> = event.mids;
  void channelMids;
});
const l2Sub = await l2Channel({ transport: new WebSocketTransport() }, { c: "BTC", s: 5, m: 2 }, (event: L2Event) => {
  const coin: string = "s" in event ? event.s.coin : event.u.c;
  void coin;
});
const pacSub = await pacChannel({ transport: new WebSocketTransport() }, (event: PacEvent) => {
  const dex: string | undefined = event[0]?.[0];
  void dex;
});
const sacSub = await sacChannel({ transport: new WebSocketTransport() }, (event: SacEvent) => {
  const markPx: string | undefined = event["@1"]?.markPx;
  void markPx;
});
void [mids, wrongMids, book, block, subscription, l2Sub, pacSub, sacSub];
const input = { a: 0, b: true, p: "1", s: "1", r: false, t: { limit: { tif: "Gtc" as const } } };
const action = buildOrder({ orders: [input] });
const client = new ExchangeClient(config);
const signed = await client.sign(action);
const submitted: OrderSuccessResponse = await client.submit(signed);
const executed: OrderSuccessResponse = await client.execute(action);
const staged: OrderSuccessResponse = await submitAction(config, await signAction(config, action));
const direct: OrderSuccessResponse = await executeAction(config, action);
const outcome: OrderOutcome = await createOrderBatcher(config).enqueue(input);
void [submitted, executed, staged, direct, outcome];
// @ts-expect-error The published type exposes an immutable signature.
signed.signature.v = 28;
// @ts-expect-error Signed action fields are immutable as well.
signed.action.type = "cancel";
// @ts-expect-error Operation-specific inputs retain their literal union types.
buildOrder({ orders: [{ ...input, t: { limit: { tif: "invalid" } } }] });
