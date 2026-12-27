//! The GPU arbiter: one heavy GPU task at a time.
//!
//! The design document locks this in from day one (§11) — the local model
//! and the engine already competed for one card, and this machine's morning
//! black screen is the precedent. The arbiter is a process-wide ticket:
//! heavy operations (an editor boot with its render warm-up, a vork
//! path-traced render) hold it for their duration, so two studios never
//! melt into one GPU. Craft baking stays outside for now — its defaults
//! are CPU-bound and the measured bakes are sub-second; it joins the
//! moment a GPU-hungry bake is measured. The VRAM budget question ("what
//! to evict when model and engine do not fit together") is a parked
//! follow-up — the arbiter serializes, it does not evict.

use tokio::sync::Semaphore;

/// One heavy GPU task runs at a time, process-wide: studios, agent tools
/// and tests all ride this static.
static HEAVY: Semaphore = Semaphore::const_new(1);

/// A held ticket; dropping it releases the slot for the next heavy task.
pub struct HeavyGpuGuard {
    _permit: tokio::sync::SemaphorePermit<'static>,
}

/// Acquire the heavy-GPU slot. Hold the guard across the whole operation —
/// the acquire point decides the queue order, the drop point releases.
pub async fn heavy_gpu_task() -> HeavyGpuGuard {
    let permit = HEAVY.acquire().await.expect("arbiter semaphore is never closed");
    HeavyGpuGuard { _permit: permit }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// The serialization proof: the second heavy task cannot start before
    /// the first guard drops. Wall-clock is honest here — the ticket is
    /// the mechanism under test, not machine speed (the release-timing
    /// lesson from the review panel).
    #[tokio::test]
    async fn second_heavy_task_waits_for_the_first_guard() {
        let first = heavy_gpu_task().await;
        let started = std::time::Instant::now();
        let holder = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(150)).await;
            drop(first);
        });
        let _second = heavy_gpu_task().await;
        let waited = started.elapsed();
        holder.await.unwrap();
        assert!(
            waited >= Duration::from_millis(140),
            "the second ticket must wait for the first guard: waited {waited:?}"
        );
    }
}
