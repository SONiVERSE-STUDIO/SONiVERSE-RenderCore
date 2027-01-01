//! Preallocated workers for wide D1 scenes. Only the producer waits for
//! completion. Each job consumes the current hop, never a future audio block.
use super::{Renderer, RouteState, SUB_HOP};
use std::{
    sync::{Arc, Condvar, Mutex},
    thread,
};

type Stereo = [[f32; SUB_HOP]; 2];

struct Job {
    core: Renderer,
    outputs: Vec<Stereo>,
    time: f64,
    pending: bool,
    stop: bool,
}

struct Slot {
    job: Mutex<Job>,
    signal: Condvar,
}

pub(super) struct Worker {
    slot: Arc<Slot>,
    handle: Option<thread::JoinHandle<()>>,
}

impl Job {
    fn render(&mut self) {
        for (i, output) in self.outputs.iter_mut().enumerate() {
            self.core.sub_l.fill(0.);
            self.core.sub_r.fill(0.);
            self.core.render_route_subblock(i, self.time);
            *output = [self.core.sub_l, self.core.sub_r];
        }
    }
}

impl Slot {
    fn run(&self) {
        let mut job = self.job.lock().unwrap();
        loop {
            while !job.pending && !job.stop {
                job = self.signal.wait(job).unwrap();
            }
            if job.stop {
                break;
            }
            job.render();
            job.pending = false;
            self.signal.notify_one();
        }
    }
}

impl Worker {
    fn new(core: Renderer) -> std::io::Result<Self> {
        let slot = Arc::new(Slot {
            job: Mutex::new(Job {
                core,
                outputs: Vec::new(),
                time: 0.,
                pending: false,
                stop: false,
            }),
            signal: Condvar::new(),
        });
        let task = slot.clone();
        let handle = thread::Builder::new()
            .name("d1-source".into())
            .spawn(move || {
                // If a source panics, wake the producer to observe the poisoned lock.
                if std::panic::catch_unwind(|| task.run()).is_err() {
                    task.signal.notify_all();
                }
            })?;
        Ok(Self {
            slot,
            handle: Some(handle),
        })
    }

    pub(super) fn submit(&self, pcm: &[f32], time: f64) -> anyhow::Result<()> {
        let mut job = self
            .slot
            .job
            .lock()
            .map_err(|_| anyhow::anyhow!("D1 worker stopped"))?;
        job.core.in_fifo.copy_from_slice(pcm);
        job.time = time;
        job.pending = true;
        self.slot.signal.notify_one();
        Ok(())
    }

    pub(super) fn mix(&self, left: &mut [f32], right: &mut [f32]) -> anyhow::Result<()> {
        let mut job = self
            .slot
            .job
            .lock()
            .map_err(|_| anyhow::anyhow!("D1 worker stopped"))?;
        while job.pending {
            job = self
                .slot
                .signal
                .wait(job)
                .map_err(|_| anyhow::anyhow!("D1 worker stopped"))?;
        }
        // Accumulate individual source contributions in the original order.
        for [l, r] in &job.outputs {
            for i in 0..SUB_HOP {
                left[i] += l[i];
                right[i] += r[i];
            }
        }
        Ok(())
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.slot.job.lock().unwrap_or_else(|e| e.into_inner()).stop = true;
        self.slot.signal.notify_one();
        if let Some(thread) = self.handle.take() {
            let _ = thread.join();
        }
    }
}

// Prepare everything before the first sample. Keep serial rendering on
// small machines or if the OS cannot start the requested threads.
pub(super) fn configure(renderer: &mut Renderer, empty: impl Fn() -> Renderer) {
    let count = thread::available_parallelism().map_or(1, |n| (n.get() / 2).clamp(1, 8));
    if count < 2 {
        return;
    }
    for _ in 1..count {
        let Ok(worker) = Worker::new(empty()) else {
            renderer.workers.clear();
            return;
        };
        renderer.workers.push(worker);
    }
    // LFE filtering and its delayed summation stay on the producer.
    let (dry, lfe): (Vec<RouteState>, Vec<_>) = std::mem::take(&mut renderer.routes)
        .into_iter()
        .partition(|r| !r.route.lfe);
    let width = dry.len().div_ceil(count);
    let mut sources = dry.into_iter();
    renderer.routes.extend(sources.by_ref().take(width));
    renderer.routes.extend(lfe);
    for worker in &renderer.workers {
        let mut job = worker.slot.job.lock().unwrap();
        job.core.routes.extend(sources.by_ref().take(width));
        let n = job.core.routes.len();
        job.outputs.resize(n, [[0.; SUB_HOP]; 2]);
    }
}
