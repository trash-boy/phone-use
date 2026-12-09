//! Shared scroll traversal and endpoint hysteresis. Platform pages retain their hit-testing and row provenance.
use crate::context::{ExecutionContext, ExecutionError, LocalFuture};
use ictl_protocol::{ElementSelector, ScrollCollect, ScrollSearch, ScrollStop};
use std::time::Duration;

/// Ordered content, geometry and foreground; never the requested swipe distance or a set of labels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewportFingerprint(pub Vec<String>);
pub trait ScrollPage: Clone {
    type Row;
    fn context_identity(&self) -> Option<String>;
    fn fingerprint(&self) -> Option<ViewportFingerprint>;
    fn reachable(&self, text: &str, selector: &ElementSelector, index: usize, exact: bool) -> bool;
    /// Unique local candidate identity including provenance/neighbours. Ambiguous identities return None.
    fn target_identity(&self, text: &str, selector: &ElementSelector, index: usize) -> Option<String>;
    fn rows(&self, before: Option<&Self>, scan: &ScrollCollect) -> Vec<Self::Row>;
    fn contains(&self, scan: &ScrollCollect) -> bool;
    fn identity_frame(&self, _at: Duration) -> Option<crate::identity::IdentityFrame> {
        None
    }
    fn target_index(&self, _text: &str, _selector: &ElementSelector, _index: usize) -> Option<usize> {
        None
    }
    fn validate_collection(&self, _before: &Self, _scan: &ScrollCollect) -> Result<(), ExecutionError> {
        Ok(())
    }
}
pub trait ScrollBackend {
    type Page: ScrollPage;
    fn page<'a>(&'a mut self, cx: &'a ExecutionContext<'_>) -> LocalFuture<'a, Result<Self::Page, ExecutionError>>;
    /// Must await contact release, even when cx is cancelled. Never race this future against cancellation.
    fn scroll<'a>(
        &'a mut self,
        down: bool,
        x: Option<f64>,
        small: bool,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, Result<(), ExecutionError>>;
}

/// Explicit, bounded target-at-rest fallback when visual evidence cannot confirm stability.
pub async fn landed<B: ScrollBackend>(b: &mut B, cx: &ExecutionContext<'_>) -> Result<B::Page, ExecutionError> {
    let budget = cx.child(Duration::from_millis(2500));
    let mut previous = budget.run(b.page(&budget)).await?;
    loop {
        // Explicit localization may pay for trees; automatic settle never reaches this path.
        budget.sleep(Duration::from_millis(250)).await?;
        let next = budget.run(b.page(&budget)).await?;
        if previous.context_identity() != next.context_identity() {
            return Err(ExecutionError::ContextChanged);
        }
        if previous.fingerprint().is_some() && previous.fingerprint() == next.fingerprint() {
            return Ok(next);
        }
        previous = next;
    }
}
#[derive(Default)]
struct Endpoint {
    unchanged: u32,
}
impl Endpoint {
    fn observe<P: ScrollPage>(&mut self, before: &P, after: &P, small: bool) -> bool {
        let unchanged = before.fingerprint().is_some() && before.fingerprint() == after.fingerprint();
        if !unchanged {
            self.unchanged = 0;
        } else if small {
            self.unchanged += 1;
        }
        // First unchanged full stroke triggers two small same-direction probes within the caller's limit.
        self.unchanged >= 2
    }
}
pub struct SearchReport<P> {
    pub page: P,
    pub scrolls: u32,
    pub back: u32,
    pub at_end: bool,
}
pub async fn find_with_scroll<B: ScrollBackend>(
    b: &mut B,
    mut page: B::Page,
    text: &str,
    selector: &ElementSelector,
    index: usize,
    search: ScrollSearch,
    cx: &ExecutionContext<'_>,
) -> Result<SearchReport<B::Page>, ExecutionError> {
    let (mut scrolls, mut back, mut partial, mut at_end) = (0, 0, None, false);
    let mut endpoint = Endpoint::default();
    let mut small = false;
    loop {
        cx.checkpoint()?;
        if page.reachable(text, selector, index, true) {
            break;
        }
        if partial.is_none() && page.reachable(text, selector, index, false) {
            partial = Some(scrolls);
        }
        if at_end || scrolls >= search.max {
            break;
        }
        b.scroll(search.down, None, small, cx).await?;
        let next = landed(b, cx).await?;
        if page.context_identity() != next.context_identity() {
            return Err(ExecutionError::ContextChanged);
        }
        scrolls += 1;
        at_end = endpoint.observe(&page, &next, small);
        small = page.fingerprint().is_some() && page.fingerprint() == next.fingerprint();
        page = next;
    }
    if !page.reachable(text, selector, index, true)
        && !page.reachable(text, selector, index, false)
        && let Some(at) = partial
    {
        // Returning to a contains-only match also consumes the total search input limit.
        while back <= scrolls - at && scrolls + back < search.max && !page.reachable(text, selector, index, false) {
            cx.checkpoint()?;
            b.scroll(!search.down, None, false, cx).await?;
            let next = landed(b, cx).await?;
            if page.context_identity() != next.context_identity() {
                return Err(ExecutionError::ContextChanged);
            }
            page = next;
            back += 1;
        }
    }
    if scrolls + back > 0 && page.reachable(text, selector, index, false) {
        let identity = page.target_identity(text, selector, index).ok_or(ExecutionError::AmbiguousIdentity)?;
        let old_frame = page.identity_frame(cx.now());
        let fresh = landed(b, cx).await?;
        if page.context_identity() != fresh.context_identity() {
            return Err(ExecutionError::ContextChanged);
        }
        if fresh.target_identity(text, selector, index).as_ref() != Some(&identity) {
            return Err(ExecutionError::ContextChanged);
        }
        if let Some(before) = old_frame {
            let after = fresh.identity_frame(cx.now()).ok_or(ExecutionError::ContextChanged)?;
            let from = page.target_index(text, selector, index).ok_or(ExecutionError::ContextChanged)?;
            let to = fresh.target_index(text, selector, index).ok_or(ExecutionError::ContextChanged)?;
            if !crate::identity::associate(&before, &after)?
                .iter()
                .any(|track| track.before == from && track.after == to)
            {
                return Err(ExecutionError::ContextChanged);
            }
        }
        page = fresh;
    }
    Ok(SearchReport { page, scrolls, back, at_end })
}
pub struct CollectionReport<P: ScrollPage> {
    pub page: P,
    pub rows: Vec<P::Row>,
    pub scrolls: u32,
    pub reason: ScrollStop,
}
pub async fn scroll_collect<B: ScrollBackend>(
    b: &mut B,
    scan: &ScrollCollect,
    cx: &ExecutionContext<'_>,
) -> Result<CollectionReport<B::Page>, ExecutionError> {
    let mut page = cx.run(b.page(cx)).await?;
    let mut previous = None;
    let mut rows = Vec::new();
    let mut scrolls = 0;
    let mut endpoint = Endpoint::default();
    let (mut small, mut end) = (false, false);
    loop {
        cx.checkpoint()?;
        if let Some(before) = previous.as_ref() {
            page.validate_collection(before, scan)?;
        }
        rows.extend(page.rows(previous.as_ref(), scan).into_iter().take(scan.limit.saturating_sub(rows.len())));
        let reason = if page.contains(scan) {
            Some(ScrollStop::Found)
        } else if rows.len() >= scan.limit {
            Some(ScrollStop::Limit)
        } else if end {
            Some(ScrollStop::End)
        } else if scrolls >= scan.max_scrolls {
            Some(ScrollStop::MaxScrolls)
        } else {
            None
        };
        if let Some(reason) = reason {
            return Ok(CollectionReport { page, rows, scrolls, reason });
        }
        b.scroll(scan.down, scan.x, small, cx).await?;
        let next = landed(b, cx).await?;
        if page.context_identity() != next.context_identity() {
            return Err(ExecutionError::ContextChanged);
        }
        scrolls += 1;
        end = endpoint.observe(&page, &next, small);
        small = page.fingerprint().is_some() && page.fingerprint() == next.fingerprint();
        previous = Some(page);
        page = next;
    }
}
