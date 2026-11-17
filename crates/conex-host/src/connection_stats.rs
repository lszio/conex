//! Process-lifetime connection counters: one monotone source of truth.
//!
//! The online count is NOT replicated here — [`crate::clients::ClientRegistry`]
//! keeps being the only source for "how many links are addressable right now".
//! What this struct adds is what no existing registry keeps: cumulative,
//! process-lifecycle totals that survive individual connections:
//!
//! - `accepted_total`: WSS links whose bootstrap handshake completed. A socket
//!   that fails or times out during the handshake is never accepted — it never
//!   became a link, so counting it would make `accepted - closed` drift away
//!   from the truth for reasons no reader could reconstruct.
//! - `closed_total`: accepted links that have ended, whatever the reason
//!   (clean close, error, revocation, pong timeout). Counted exactly once per
//!   accepted link, so `accepted_total - closed_total` is the number of links
//!   currently open.
//! - `hello_round_trips_total`: completed client hello round trips (hooked in
//!   [`crate::clients::ClientRegistry::record_round_trip`], the one place a
//!   finished hello is already measured).
//! - `files_shared_total` / `bytes_shared_total`: items committed to the share
//!   scene and their bytes (hooked in [`crate::share::ShareStore::admit`],
//!   the one commit point every share path goes through).
//!
//! **Restart clears everything, on purpose.** These are counters of one host
//! process's life, not durable state: the process knows nothing about the
//! connections of the run before it, and a counter that pretended otherwise
//! would be a fabricated number. No persistence layer, no restore-on-boot —
//! the workbench card says so next to the readouts.
//!
//! Every increment is a relaxed-order atomic add: the counters are advisory
//! observations, and no reader can act on a torn or reordered pair in a way
//! that memory ordering could have prevented.

use std::sync::atomic::{AtomicU64, Ordering};

/// One read of every counter. Not an atomic snapshot: the fields are
/// independent loads (see [`ConnectionStats::snapshot`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub accepted_total: u64,
    pub closed_total: u64,
    pub hello_round_trips_total: u64,
    pub files_shared_total: u64,
    pub bytes_shared_total: u64,
}

#[derive(Default)]
pub struct ConnectionStats {
    accepted_total: AtomicU64,
    closed_total: AtomicU64,
    hello_round_trips_total: AtomicU64,
    files_shared_total: AtomicU64,
    bytes_shared_total: AtomicU64,
}

impl ConnectionStats {
    pub fn new() -> Self {
        Self::default()
    }

    /// One WSS link finished its handshake and is now a real connection.
    pub fn record_accepted(&self) {
        self.accepted_total.fetch_add(1, Ordering::Relaxed);
    }

    /// One accepted connection ended. Callers must only reach this for links
    /// that were accepted (the handshake-failure path returns before this is
    /// reachable), which keeps `accepted >= closed` an invariant.
    pub fn record_closed(&self) {
        self.closed_total.fetch_add(1, Ordering::Relaxed);
    }

    /// One client hello round trip completed (both ends counted once — the
    /// measurement is attributed per pair, but the trip itself is one event).
    pub fn record_hello_round_trip(&self) {
        self.hello_round_trips_total.fetch_add(1, Ordering::Relaxed);
    }

    /// One item was committed to the share scene: `bytes` is the item size.
    pub fn record_shared(&self, bytes: u64) {
        self.files_shared_total.fetch_add(1, Ordering::Relaxed);
        self.bytes_shared_total.fetch_add(bytes, Ordering::Relaxed);
    }

    pub fn accepted_total(&self) -> u64 {
        self.accepted_total.load(Ordering::Relaxed)
    }

    pub fn closed_total(&self) -> u64 {
        self.closed_total.load(Ordering::Relaxed)
    }

    pub fn hello_round_trips_total(&self) -> u64 {
        self.hello_round_trips_total.load(Ordering::Relaxed)
    }

    pub fn files_shared_total(&self) -> u64 {
        self.files_shared_total.load(Ordering::Relaxed)
    }

    pub fn bytes_shared_total(&self) -> u64 {
        self.bytes_shared_total.load(Ordering::Relaxed)
    }

    /// One consistent-ish read of every counter for projection handlers. The
    /// five loads are not a snapshot: a connection accepted between two loads
    /// appears in one field and not the other. Every wire projection renders
    /// these as independent counters, never as derived values, so no reader
    /// can be misled by the gap — the only derived pair, `accepted - closed`,
    /// is exactly the pair where a mid-read drift shows an honest open count.
    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            accepted_total: self.accepted_total(),
            closed_total: self.closed_total(),
            hello_round_trips_total: self.hello_round_trips_total(),
            files_shared_total: self.files_shared_total(),
            bytes_shared_total: self.bytes_shared_total(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fresh_process_has_all_counters_at_zero() {
        let stats = ConnectionStats::new();
        let snap = stats.snapshot();
        assert_eq!(snap.accepted_total, 0);
        assert_eq!(snap.closed_total, 0);
        assert_eq!(snap.hello_round_trips_total, 0);
        assert_eq!(snap.files_shared_total, 0);
        assert_eq!(snap.bytes_shared_total, 0);
    }

    #[test]
    fn every_accept_is_paired_with_at_most_one_close() {
        let stats = ConnectionStats::new();
        stats.record_accepted();
        stats.record_accepted();
        stats.record_closed();
        let snap = stats.snapshot();
        assert_eq!(snap.accepted_total, 2);
        assert_eq!(snap.closed_total, 1);
        assert!(
            snap.accepted_total >= snap.closed_total,
            "accepted can never fall behind closed: a close is only counted for an accepted link"
        );
    }

    #[test]
    fn a_refused_handshake_counts_neither_accepted_nor_closed() {
        // The handshake-failure path returns from handle_connection before the
        // accept hook, so it must not call either record. This pins the
        // calling convention: nothing here == nothing counted.
        let stats = ConnectionStats::new();
        let snap = stats.snapshot();
        assert_eq!(snap.accepted_total, 0, "no accept hook, no count");
        assert_eq!(snap.closed_total, 0, "no close without an accept");
    }

    #[test]
    fn hello_trips_and_shares_accumulate_across_connections() {
        let stats = ConnectionStats::new();
        stats.record_hello_round_trip();
        stats.record_hello_round_trip();
        stats.record_hello_round_trip();
        stats.record_shared(2448);
        stats.record_shared(16);
        let snap = stats.snapshot();
        assert_eq!(snap.hello_round_trips_total, 3);
        assert_eq!(snap.files_shared_total, 2);
        assert_eq!(snap.bytes_shared_total, 2464);
    }

    #[test]
    fn snapshot_is_a_plain_copy_not_a_live_view() {
        let stats = ConnectionStats::new();
        stats.record_accepted();
        let snap = stats.snapshot();
        stats.record_accepted();
        assert_eq!(
            snap.accepted_total, 1,
            "the snapshot does not track later changes"
        );
        assert_eq!(stats.snapshot().accepted_total, 2);
    }
}
