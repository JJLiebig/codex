//! Recover the negotiated Windows console input mode and drop stale events.

use std::pin::Pin;
use std::task::Context;
use std::task::Poll;

use tokio_stream::Stream;

use crate::tui::windows_console::ensure_input_mode;

pub(in crate::tui) struct OwnedEventStream {
    inner: Option<crossterm::event::EventStream>,
    discarding_stale_events: bool,
}

impl Default for OwnedEventStream {
    fn default() -> Self {
        if let Err(err) = ensure_input_mode() {
            tracing::warn!(error = %err, "failed to restore Windows terminal input mode");
        }
        Self {
            inner: Some(crossterm::event::EventStream::new()),
            discarding_stale_events: false,
        }
    }
}

impl Stream for OwnedEventStream {
    type Item = std::io::Result<crossterm::event::Event>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if !self.discarding_stale_events && self.recover_runtime_drift() {
            self.discarding_stale_events = true;
        }
        let mut stale_event_budget = MAX_RECOVERY_DISCARDS_PER_POLL;
        loop {
            let result = Pin::new(
                self.inner
                    .get_or_insert_with(crossterm::event::EventStream::new),
            )
            .poll_next(cx);
            if self.discarding_stale_events {
                match &result {
                    Poll::Ready(Some(Ok(_))) => {
                        stale_event_budget -= 1;
                        if stale_event_budget == 0 {
                            cx.waker().wake_by_ref();
                            return Poll::Pending;
                        }
                        continue;
                    }
                    Poll::Pending => {
                        // Building the replacement stream synchronized with Crossterm's global
                        // reader, so no event from the old stream can be published after this.
                        self.discarding_stale_events = false;
                        return Poll::Pending;
                    }
                    Poll::Ready(Some(Err(_))) | Poll::Ready(None) => {
                        self.discarding_stale_events = false;
                        return result;
                    }
                }
            }
            // EventStream can start its blocking reader before returning Pending.
            if self.recover_runtime_drift() {
                match &result {
                    Poll::Ready(Some(Ok(_))) => {
                        self.discarding_stale_events = true;
                        stale_event_budget -= 1;
                        continue;
                    }
                    Poll::Pending => {
                        self.discarding_stale_events = true;
                        continue;
                    }
                    Poll::Ready(Some(Err(_))) | Poll::Ready(None) => return result,
                }
            }
            return result;
        }
    }
}

impl OwnedEventStream {
    fn recover_runtime_drift(&mut self) -> bool {
        match ensure_input_mode() {
            Ok(true) => {
                self.inner.take();
                super::super::flush_terminal_input_buffer();
                self.inner = Some(crossterm::event::EventStream::new());
                true
            }
            Ok(false) => false,
            Err(err) => {
                tracing::warn!(error = %err, "failed to recover Windows terminal input mode");
                false
            }
        }
    }
}

const MAX_RECOVERY_DISCARDS_PER_POLL: usize = 32;

#[cfg(test)]
#[path = "native_windows_input_tests.rs"]
mod tests;
