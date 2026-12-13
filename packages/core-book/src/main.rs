//! Convert a height-tagged L4 snapshot plus synchronized order status and raw
//! book diff batches to complete L2 snapshots on stdout. No networking or keys.
use chrono::NaiveDateTime;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap},
    env,
    fs::File,
    io::{self, BufRead, BufReader, Write},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const SCALE: u128 = 100_000_000;
fn amount(s: &Value) -> Result<u128> {
    let s = s.as_str().ok_or("missing decimal")?;
    let (a, b) = s.split_once('.').unwrap_or((s, ""));
    if b.len() > 8 || a.is_empty() || !a.bytes().chain(b.bytes()).all(|n| n.is_ascii_digit()) {
        return Err("invalid decimal".into());
    }
    let n = format!("{a}{b:0<8}").parse::<u128>()?;
    if n == 0 {
        return Err("zero price or size".into());
    }
    Ok(n)
}
fn decimal(x: u128) -> String {
    format!("{}.{:08}", x / SCALE, x % SCALE)
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_string()
}
fn id(v: &Value) -> Result<u64> {
    Ok(v["oid"].as_u64().ok_or("missing oid")?)
}
fn height(v: &Value) -> Result<u64> {
    Ok(v["block_number"].as_u64().ok_or("missing height")?)
}
fn millis(v: &Value) -> Result<i64> {
    if let Some(time) = v.as_i64() {
        return Ok(time);
    }
    let text = v
        .as_str()
        .ok_or("missing block time")?
        .trim_end_matches('Z');
    Ok(text.parse::<NaiveDateTime>()?.and_utc().timestamp_millis())
}
#[derive(Default)]
struct Book {
    height: u64,
    orders: HashMap<u64, (usize, u128, u128)>,
    levels: [BTreeMap<u128, (u128, usize)>; 2],
}
impl Book {
    fn add(&mut self, oid: u64, side: usize, px: u128, sz: u128) -> Result<()> {
        if self.orders.insert(oid, (side, px, sz)).is_some() {
            return Err("duplicate oid".into());
        }
        let level = self.levels[side].entry(px).or_default();
        level.0 = level.0.checked_add(sz).ok_or("level overflow")?;
        level.1 += 1;
        Ok(())
    }
    fn remove(&mut self, oid: u64, px: u128) -> Result<(usize, u128)> {
        let (side, price, sz) = self.orders.remove(&oid).ok_or("missing order")?;
        if price != px {
            return Err("inconsistent price".into());
        }
        let level = self.levels[side].get_mut(&px).ok_or("missing level")?;
        level.0 -= sz;
        level.1 -= 1;
        if level.1 == 0 {
            self.levels[side].remove(&px);
        }
        Ok((side, sz))
    }
    fn load(snapshot: &Value, coin: &str) -> Result<Self> {
        let mut book = Book {
            height: snapshot[0].as_u64().ok_or("snapshot requires height")?,
            ..Default::default()
        };
        let entry = snapshot[1]
            .as_array()
            .ok_or("invalid snapshot")?
            .iter()
            .find(|row| row[0] == coin)
            .ok_or("unknown market")?;
        for side in 0..2 {
            for order in entry[1][side].as_array().ok_or("invalid side")? {
                if order["isTrigger"] != true {
                    book.add(
                        id(order)?,
                        side,
                        amount(&order["limitPx"])?,
                        amount(&order["sz"])?,
                    )?;
                }
            }
        }
        Ok(book)
    }
    fn apply(&mut self, coin: &str, status: &Value, diffs: &Value) -> Result<Value> {
        if height(diffs)? != self.height + 1
            || height(status)? != height(diffs)?
            || status["block_time"] != diffs["block_time"]
        {
            return Err("block gap or mismatched streams, restart from snapshot".into());
        }
        let mut sides = HashMap::new();
        for item in status["events"].as_array().ok_or("missing statuses")? {
            let o = &item["order"];
            if o["coin"] == coin {
                sides.insert(
                    id(o)?,
                    match o["side"].as_str() {
                        Some("B") => 0,
                        Some("A") => 1,
                        _ => return Err("unknown side".into()),
                    },
                );
            }
        }
        for item in diffs["events"].as_array().ok_or("missing diffs")? {
            if item["coin"] != coin {
                continue;
            }
            let oid = id(item)?;
            let px = amount(&item["px"])?;
            let diff = &item["raw_book_diff"];
            if diff == "remove" {
                self.remove(oid, px)?;
            } else if let Some(new) = diff.get("new") {
                // Queue position does not affect price-level size or count.
                self.add(
                    oid,
                    *sides.get(&oid).ok_or("new order missing status")?,
                    px,
                    amount(&new["sz"])?,
                )?;
            } else if let Some(update) = diff.get("update") {
                let (side, sz) = self.remove(oid, px)?;
                if amount(&update["origSz"])? != sz {
                    return Err("inconsistent prior quantity".into());
                }
                self.add(oid, side, px, amount(&update["newSz"])?)?;
            } else {
                return Err("unsupported book diff".into());
            }
        }
        self.height += 1;
        let encode = |(px, (sz, n)): (&u128, &(u128, usize))| json!({"px":decimal(*px),"sz":decimal(*sz),"n":n});
        let bids: Vec<_> = self.levels[0].iter().rev().take(20).map(encode).collect();
        let asks: Vec<_> = self.levels[1].iter().take(20).map(encode).collect();
        Ok(
            json!({"height":self.height,"coin":coin,"time":millis(&diffs["block_time"])?,"levels":[bids,asks]}),
        )
    }
}
fn main() -> Result<()> {
    let args: Vec<_> = env::args().collect();
    if args.len() != 4 {
        return Err(
            "expected SNAPSHOT COIN ORDER_STATUS_FILE, raw book diff batches on stdin".into(),
        );
    }
    let coin = &args[2];
    let mut book = Book::load(
        &serde_json::from_reader(BufReader::new(File::open(&args[1])?))?,
        coin,
    )?;
    let mut statuses = BufReader::new(File::open(&args[3])?).lines();
    let mut out = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        let batch: Value = serde_json::from_str(&line?)?;
        if height(&batch)? <= book.height {
            continue;
        }
        let status = loop {
            let row: Value =
                serde_json::from_str(&statuses.next().ok_or("missing status batch")??)?;
            if height(&row)? > book.height {
                break row;
            }
        };
        writeln!(out, "{}", book.apply(coin, &status, &batch)?)?;
        out.flush()?;
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn replay() -> Result<()> {
        let mut book = Book::load(
            &json!([10,[["BTC",[[{"oid":1,"limitPx":"100","sz":"0.10000001"}],[]]]]]),
            "BTC",
        )?;
        let statuses = json!({"block_number":11,"block_time":"2026-01-01T00:00:00.123","events":[{"order":{"coin":"BTC","oid":2,"side":"B"}}]});
        let mut diffs = statuses.clone();
        diffs["events"] = json!([
          {"coin":"BTC","oid":2,"px":"100.0","raw_book_diff":{"new":{"sz":"0.2"}}},
          {"coin":"BTC","oid":1,"px":"100","raw_book_diff":{"update":{"origSz":"0.10000001","newSz":"0.15"}}}
        ]);
        let result = book.apply("BTC", &statuses, &diffs)?;
        assert_eq!(
            result["levels"][0][0],
            json!({"px":"100","sz":"0.35","n":2})
        );
        assert!(book.apply("BTC", &statuses, &diffs).is_err());
        book.remove(1, 100 * SCALE)?;
        assert_eq!(book.levels[0][&(100 * SCALE)], (20000000, 1));
        Ok(())
    }
}
