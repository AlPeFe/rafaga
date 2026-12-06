use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

use crate::decoder::{DecodeVariant, DecodedImage, decode_file};

const MAX_CACHE_ENTRIES: usize = 8;
const MAX_CACHE_BYTES: usize = 220 * 1024 * 1024; // 220 MiB lean RAM cap

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CacheKey {
    pub path: PathBuf,
    pub variant: DecodeVariant,
}

#[derive(Clone)]
pub enum CacheResult {
    Ready(Arc<DecodedImage>),
    Error(String),
}

struct CacheItem {
    result: CacheResult,
    last_used: u64,
    bytes: usize,
}

struct DecodeJob {
    key: CacheKey,
    priority: u8,
    generation: u64,
}

struct SharedState {
    entries: HashMap<CacheKey, CacheItem>,
    in_flight: HashSet<CacheKey>,
    queue: Vec<DecodeJob>,
    generation: u64,
    tick: u64,
    pinned: HashSet<CacheKey>,
    max_texture_dim: usize,
    shutdown: bool,
    repaint_ctx: Option<egui::Context>,
}

pub struct ImageCache {
    shared: Arc<(Mutex<SharedState>, Condvar)>,
    workers: Vec<thread::JoinHandle<()>>,
}

impl ImageCache {
    pub fn new(max_texture_dim: usize, repaint_ctx: Option<egui::Context>) -> Self {
        // Two workers allow simultaneous instant RAF preview + real RAW decode
        // without causing excessive RAM spikes on 40 MP folders.
        let worker_count = 2;

        let shared = Arc::new((
            Mutex::new(SharedState {
                entries: HashMap::new(),
                in_flight: HashSet::new(),
                queue: Vec::new(),
                generation: 0,
                tick: 0,
                pinned: HashSet::new(),
                max_texture_dim,
                shutdown: false,
                repaint_ctx,
            }),
            Condvar::new(),
        ));

        let mut workers = Vec::with_capacity(worker_count);
        for idx in 0..worker_count {
            let shared_clone = Arc::clone(&shared);
            let handle = thread::Builder::new()
                .name(format!("rafaga-dec-{idx}"))
                .spawn(move || worker_loop(shared_clone))
                .expect("failed to spawn decoder worker");
            workers.push(handle);
        }

        Self { shared, workers }
    }

    pub fn set_repaint_ctx(&self, ctx: egui::Context) {
        let (lock, _) = &*self.shared;
        if let Ok(mut st) = lock.lock() {
            st.repaint_ctx = Some(ctx);
        }
    }

    pub fn get(&self, path: &Path, variant: DecodeVariant) -> Option<CacheResult> {
        let (lock, _) = &*self.shared;
        let mut st = lock.lock().ok()?;
        st.tick += 1;
        let tick = st.tick;
        let key = CacheKey {
            path: path.to_path_buf(),
            variant,
        };
        let item = st.entries.get_mut(&key)?;
        item.last_used = tick;
        Some(item.result.clone())
    }

    /// Prioritizes decoding `primary` keys (e.g. instant RAF preview + real RAW),
    /// followed by `prefetch` keys.
    pub fn request_focus(
        &self,
        primary: &[(PathBuf, DecodeVariant)],
        prefetch: &[(PathBuf, DecodeVariant)],
    ) {
        let (lock, cvar) = &*self.shared;
        let Ok(mut st) = lock.lock() else {
            return;
        };

        st.generation += 1;
        let generation = st.generation;
        st.pinned.clear();
        st.queue.clear();

        for (i, (p, v)) in primary.iter().enumerate() {
            let key = CacheKey {
                path: p.clone(),
                variant: *v,
            };
            st.pinned.insert(key.clone());
            enqueue_if_needed(&mut st, key, i.min(9) as u8, generation);
        }

        for (i, (p, v)) in prefetch.iter().enumerate() {
            let key = CacheKey {
                path: p.clone(),
                variant: *v,
            };
            let prio = (10 + i).min(255) as u8;
            enqueue_if_needed(&mut st, key, prio, generation);
        }

        if !st.queue.is_empty() {
            cvar.notify_all();
        }
    }

    /// Enqueues an on-demand high-priority variant (e.g. full 40 MP JPEG on zoom)
    /// without clearing existing pinned items.
    pub fn request_upgrade(&self, path: &Path, variant: DecodeVariant) {
        let (lock, cvar) = &*self.shared;
        let Ok(mut st) = lock.lock() else {
            return;
        };
        let key = CacheKey {
            path: path.to_path_buf(),
            variant,
        };
        st.pinned.insert(key.clone());
        let generation = st.generation;
        let prev_len = st.queue.len();
        enqueue_if_needed(&mut st, key, 0, generation);
        if st.queue.len() > prev_len {
            cvar.notify_all();
        }
    }

    pub fn clear(&self) {
        let (lock, _) = &*self.shared;
        if let Ok(mut st) = lock.lock() {
            st.entries.clear();
            st.queue.clear();
            st.pinned.clear();
            st.generation += 1;
        }
    }
}

impl Drop for ImageCache {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.shared;
        if let Ok(mut st) = lock.lock() {
            st.shutdown = true;
            st.queue.clear();
        }
        cvar.notify_all();
        for handle in self.workers.drain(..) {
            let _ = handle.join();
        }
    }
}

fn enqueue_if_needed(st: &mut SharedState, key: CacheKey, priority: u8, generation: u64) {
    if st.entries.contains_key(&key) || st.in_flight.contains(&key) {
        return;
    }
    if let Some(existing) = st.queue.iter_mut().find(|j| j.key == key) {
        if priority < existing.priority {
            existing.priority = priority;
            existing.generation = generation;
        }
        return;
    }
    st.queue.push(DecodeJob {
        key,
        priority,
        generation,
    });
}

fn worker_loop(shared: Arc<(Mutex<SharedState>, Condvar)>) {
    let (lock, cvar) = &*shared;
    loop {
        let (job_key, max_dim) = {
            let mut st = match lock.lock() {
                Ok(g) => g,
                Err(_) => return,
            };
            while !st.shutdown && st.queue.is_empty() {
                st = match cvar.wait(st) {
                    Ok(g) => g,
                    Err(_) => return,
                };
            }
            if st.shutdown {
                return;
            }

            let best_idx = st
                .queue
                .iter()
                .enumerate()
                .min_by(|(_, a), (_, b)| {
                    b.generation
                        .cmp(&a.generation)
                        .then_with(|| a.priority.cmp(&b.priority))
                })
                .map(|(i, _)| i)
                .unwrap();
            let job = st.queue.swap_remove(best_idx);

            if st.entries.contains_key(&job.key) || st.in_flight.contains(&job.key) {
                continue;
            }
            st.in_flight.insert(job.key.clone());
            (job.key, st.max_texture_dim)
        };

        let decoded = decode_file(&job_key.path, job_key.variant, max_dim);

        let ctx_to_wake = {
            let mut st = match lock.lock() {
                Ok(g) => g,
                Err(_) => return,
            };
            st.in_flight.remove(&job_key);
            st.tick += 1;
            let tick = st.tick;

            let (result, bytes) = match decoded {
                Ok(img) => {
                    let b = img.approx_bytes();
                    (CacheResult::Ready(Arc::new(img)), b)
                }
                Err(err) => (CacheResult::Error(err), 0),
            };

            st.entries.insert(
                job_key,
                CacheItem {
                    result,
                    last_used: tick,
                    bytes,
                },
            );
            evict_if_needed(&mut st);
            st.repaint_ctx.clone()
        };

        if let Some(ctx) = ctx_to_wake {
            ctx.request_repaint();
        }
    }
}

fn evict_if_needed(st: &mut SharedState) {
    loop {
        let total_bytes: usize = st.entries.values().map(|v| v.bytes).sum();
        if st.entries.len() <= MAX_CACHE_ENTRIES && total_bytes <= MAX_CACHE_BYTES {
            break;
        }
        let victim = st
            .entries
            .iter()
            .filter(|(k, _)| !st.pinned.contains(*k))
            .min_by_key(|(_, v)| v.last_used)
            .map(|(k, _)| k.clone());

        match victim {
            Some(k) => {
                st.entries.remove(&k);
            }
            None => break,
        }
    }
}
