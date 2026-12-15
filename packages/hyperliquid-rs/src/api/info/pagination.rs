//! Pagination support for time-ranged Info API endpoints.
//!
//! Exact port of `packages/hyperliquid/src/api/info/_methods/_base/_pagination.ts`:
//! - Validates `max_pages >= 1` (default `100`) before the first request.
//! - Uses a running `watermark` and multiset boundary-tail deduplication (`HashMap<String, usize>`)
//!   so inclusive `startTime` overlap at the boundary millisecond is discarded without dropping
//!   new items or losing multiplicities across partial overlaps.
//! - Implements all 5 stop conditions:
//!   1. Empty page (`items.is_empty()`).
//!   2. Regressing page (`page_max < watermark`).
//!   3. Non-advancing page with nothing new (`!advancing && fresh.is_empty()`).
//!   4. Short page (`raw_len < page_limit`).
//!   5. `max_pages` reached.

use crate::api::info::types::PaginationOptions;
use crate::errors::{HyperliquidError, Result};
use futures_util::stream::{self, Stream, StreamExt};
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

/// Lazy async stream yielding deduplicated pages (`Result<Vec<T>>`) from a time-ranged Info endpoint.
///
/// Nothing is requested until the stream is polled. Dropping the stream or breaking out of a
/// polling loop stops pagination immediately without issuing further requests.
pub struct PageStream<T> {
    inner: Pin<Box<dyn Stream<Item = Result<Vec<T>>> + Send>>,
}

impl<T> Unpin for PageStream<T> {}

impl<T> Stream for PageStream<T> {
    type Item = Result<Vec<T>>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.inner.as_mut().poll_next(cx)
    }
}

impl<T: Send + 'static> PageStream<T> {
    /// Construct a `PageStream` that immediately yields a single error and then terminates.
    pub fn from_err(err: HyperliquidError) -> Self {
        let s = stream::unfold(Some(err), |maybe_err| async move {
            maybe_err.map(|e| (Err(e), None))
        });
        Self { inner: Box::pin(s) }
    }

    /// Fetch the next page, or `None` when pagination has completed.
    pub async fn next_page(&mut self) -> Option<Result<Vec<T>>> {
        self.next().await
    }

    /// Collect all remaining pages into a single flat `Vec<T>`.
    pub async fn collect_all(self) -> Result<Vec<T>> {
        collect_pages(self).await
    }

    /// Collect all remaining pages into a `Vec<Vec<T>>`, preserving page boundaries.
    pub async fn collect_pages_vec(mut self) -> Result<Vec<Vec<T>>> {
        let mut pages = Vec::new();
        while let Some(page) = self.next().await {
            pages.push(page?);
        }
        Ok(pages)
    }
}

struct PageWalkState<F, TimeFn, KeyFn> {
    fetch_page: F,
    time_of: TimeFn,
    key_of: KeyFn,
    page_limit: usize,
    options: PaginationOptions,
    validated: bool,
    watermark: Option<u64>,
    tail: HashMap<String, usize>,
    next_start_time: u64,
    page_index: usize,
    done: bool,
}

/// Fetches a time-ranged endpoint page by page as a lazy [`PageStream`].
///
/// Mirrors TypeScript `fetchPages`:
/// - Validates `options.max_pages >= 1` on the first poll before calling `fetch_page`.
/// - Advances `next_start_time` inclusively to the page's maximum timestamp (`watermark`).
/// - Tracks boundary-millisecond key multiplicities across pages so partial repeats never
///   erase earlier occurrences.
pub fn fetch_pages<T, F, Fut, TimeFn, KeyFn>(
    fetch_page: F,
    start_time: u64,
    page_limit: usize,
    time_of: TimeFn,
    key_of: KeyFn,
    options: Option<PaginationOptions>,
) -> PageStream<T>
where
    T: Send + 'static,
    F: FnMut(u64) -> Fut + Send + 'static,
    Fut: Future<Output = Result<Vec<T>>> + Send + 'static,
    TimeFn: Fn(&T) -> u64 + Send + 'static,
    KeyFn: Fn(&T) -> String + Send + 'static,
{
    let state = PageWalkState {
        fetch_page,
        time_of,
        key_of,
        page_limit,
        options: options.unwrap_or_default(),
        validated: false,
        watermark: None,
        tail: HashMap::new(),
        next_start_time: start_time,
        page_index: 0,
        done: false,
    };

    let s = stream::unfold(state, |mut st| async move {
        if st.done {
            return None;
        }

        if !st.validated {
            st.validated = true;
            if let Err(err) = st.options.validate() {
                st.done = true;
                return Some((Err(err), st));
            }
        }

        // Stop condition 5: max_pages reached.
        if st.page_index >= st.options.max_pages {
            return None;
        }

        let items = match (st.fetch_page)(st.next_start_time).await {
            Ok(items) => items,
            Err(err) => {
                st.done = true;
                return Some((Err(err), st));
            }
        };

        // Stop condition 1: empty page.
        if items.is_empty() {
            return None;
        }

        let raw_len = items.len();
        let mut page_max = 0u64;
        for (idx, item) in items.iter().enumerate() {
            let t = (st.time_of)(item);
            if idx == 0 || t > page_max {
                page_max = t;
            }
        }

        // Stop condition 2: page_max < watermark.
        if let Some(wm) = st.watermark {
            if page_max < wm {
                return None;
            }
        }

        let advancing = match st.watermark {
            None => true,
            Some(wm) => page_max > wm,
        };

        let mut fresh = Vec::with_capacity(raw_len);
        let mut boundary_occurrences: HashMap<String, usize> = HashMap::new();
        for item in items {
            let t = (st.time_of)(&item);
            if let Some(wm) = st.watermark {
                if t < wm {
                    continue;
                }
                if t == wm {
                    let key = (st.key_of)(&item);
                    let seen = st.tail.get(&key).copied().unwrap_or(0);
                    let occ = boundary_occurrences.entry(key).or_insert(0);
                    *occ += 1;
                    if *occ <= seen {
                        continue;
                    }
                }
            }
            fresh.push(item);
        }

        // Stop condition 3: !advancing && fresh.is_empty().
        if !advancing && fresh.is_empty() {
            return None;
        }

        if advancing {
            st.watermark = Some(page_max);
            st.tail.clear();
        }
        let wm = st.watermark.expect("watermark is always set after first non-empty page");
        for item in &fresh {
            if (st.time_of)(item) == wm {
                let key = (st.key_of)(item);
                *st.tail.entry(key).or_insert(0) += 1;
            }
        }

        st.page_index += 1;

        // Stop condition 4 (short page) or 5 (max_pages reached) after yielding this page.
        if raw_len < st.page_limit || st.page_index >= st.options.max_pages {
            st.done = true;
        } else {
            st.next_start_time = wm;
        }

        Some((Ok(fresh), st))
    });

    PageStream { inner: Box::pin(s) }
}

/// Drains a [`PageStream`] into a single concatenated `Vec<T>` in iteration order.
pub async fn collect_pages<T: Send + 'static>(mut pages: PageStream<T>) -> Result<Vec<T>> {
    let mut all = Vec::new();
    while let Some(page) = pages.next().await {
        all.extend(page?);
    }
    Ok(all)
}

/// Fetches all pages from a time-ranged endpoint and collects them preserving page boundaries (`Vec<Vec<T>>`).
pub async fn fetch_pages_vec<T, F, Fut, TimeFn, KeyFn>(
    fetch_page: F,
    start_time: u64,
    page_limit: usize,
    time_of: TimeFn,
    key_of: KeyFn,
    options: Option<PaginationOptions>,
) -> Result<Vec<Vec<T>>>
where
    T: Send + 'static,
    F: FnMut(u64) -> Fut + Send + 'static,
    Fut: Future<Output = Result<Vec<T>>> + Send + 'static,
    TimeFn: Fn(&T) -> u64 + Send + 'static,
    KeyFn: Fn(&T) -> String + Send + 'static,
{
    fetch_pages(fetch_page, start_time, page_limit, time_of, key_of, options)
        .collect_pages_vec()
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct Rec {
        time: u64,
        key: &'static str,
    }

    #[tokio::test]
    async fn boundary_multiplicities_survive_partial_overlap_across_pages() {
        let old = Rec { time: 0, key: "old" };
        let a = Rec { time: 1, key: "a" };
        let b = Rec { time: 1, key: "b" };
        let responses = [
            vec![old.clone(), a.clone(), a.clone()],
            vec![a.clone(), a.clone(), a.clone()],
            vec![a.clone(), a.clone(), b.clone()],
            vec![a.clone(), a.clone(), a.clone()],
        ];
        let starts = Arc::new(Mutex::new(Vec::<u64>::new()));
        let starts_ref = Arc::clone(&starts);

        let pages = fetch_pages_vec(
            move |start| {
                let mut s = starts_ref.lock().unwrap();
                s.push(start);
                let idx = (s.len() - 1).min(responses.len() - 1);
                let out = responses[idx].clone();
                async move { Ok(out) }
            },
            0,
            3,
            |r: &Rec| r.time,
            |r: &Rec| r.key.to_owned(),
            Some(PaginationOptions::new(8)),
        )
        .await
        .unwrap();

        assert_eq!(*starts.lock().unwrap(), vec![0, 1, 1, 1]);
        assert_eq!(pages, vec![vec![old, a.clone(), a.clone()], vec![a], vec![b]]);
    }

    #[tokio::test]
    async fn stops_on_empty_page() {
        let calls = Arc::new(Mutex::new(0usize));
        let calls_ref = Arc::clone(&calls);
        let all = collect_pages(fetch_pages(
            move |_start| {
                *calls_ref.lock().unwrap() += 1;
                async { Ok(Vec::<Rec>::new()) }
            },
            100,
            10,
            |r: &Rec| r.time,
            |r: &Rec| r.key.to_owned(),
            None,
        ))
        .await
        .unwrap();

        assert!(all.is_empty());
        assert_eq!(*calls.lock().unwrap(), 1);
    }

    #[tokio::test]
    async fn stops_on_regressing_page_max_below_watermark() {
        let responses = [
            vec![Rec { time: 10, key: "1" }, Rec { time: 20, key: "2" }],
            vec![Rec { time: 5, key: "0" }, Rec { time: 15, key: "x" }],
        ];
        let idx = Arc::new(Mutex::new(0usize));
        let idx_ref = Arc::clone(&idx);
        let pages = fetch_pages_vec(
            move |_start| {
                let mut i = idx_ref.lock().unwrap();
                let cur = *i;
                *i += 1;
                let out = responses[cur].clone();
                async move { Ok(out) }
            },
            0,
            2,
            |r: &Rec| r.time,
            |r: &Rec| r.key.to_owned(),
            Some(PaginationOptions::new(5)),
        )
        .await
        .unwrap();

        assert_eq!(pages.len(), 1);
        assert_eq!(*idx.lock().unwrap(), 2);
    }

    #[tokio::test]
    async fn stops_on_short_page_and_max_pages() {
        let calls = Arc::new(Mutex::new(0usize));
        let calls_ref = Arc::clone(&calls);
        let all = collect_pages(fetch_pages(
            move |start| {
                let mut c = calls_ref.lock().unwrap();
                *c += 1;
                let page_num = *c as u64;
                async move {
                    Ok(vec![
                        Rec { time: start + page_num, key: "x" },
                        Rec { time: start + page_num + 1, key: "y" },
                    ])
                }
            },
            0,
            2,
            |r: &Rec| r.time,
            |r: &Rec| format!("{}:{}", r.time, r.key),
            Some(PaginationOptions::new(3)),
        ))
        .await
        .unwrap();

        assert_eq!(*calls.lock().unwrap(), 3);
        assert_eq!(all.len(), 6);
    }

    #[tokio::test]
    async fn validates_max_pages_before_first_fetch() {
        let calls = Arc::new(Mutex::new(0usize));
        let calls_ref = Arc::clone(&calls);
        let err = collect_pages(fetch_pages(
            move |_start| {
                *calls_ref.lock().unwrap() += 1;
                async { Ok(Vec::<Rec>::new()) }
            },
            0,
            10,
            |r: &Rec| r.time,
            |r: &Rec| r.key.to_owned(),
            Some(PaginationOptions::new(0)),
        ))
        .await
        .unwrap_err();

        assert!(matches!(err, HyperliquidError::Validation(_)));
        assert_eq!(*calls.lock().unwrap(), 0);
    }

    #[tokio::test]
    async fn lazy_stream_does_not_fetch_until_polled_or_after_break() {
        let calls = Arc::new(Mutex::new(0usize));
        let calls_ref = Arc::clone(&calls);
        let mut stream = fetch_pages(
            move |start| {
                *calls_ref.lock().unwrap() += 1;
                async move {
                    Ok(vec![
                        Rec { time: start + 1, key: "a" },
                        Rec { time: start + 2, key: "b" },
                    ])
                }
            },
            0,
            2,
            |r: &Rec| r.time,
            |r: &Rec| format!("{}:{}", r.time, r.key),
            Some(PaginationOptions::new(10)),
        );

        assert_eq!(*calls.lock().unwrap(), 0);
        let first = stream.next_page().await.unwrap().unwrap();
        assert_eq!(first.len(), 2);
        assert_eq!(*calls.lock().unwrap(), 1);
        drop(stream);
        assert_eq!(*calls.lock().unwrap(), 1);
    }
}
