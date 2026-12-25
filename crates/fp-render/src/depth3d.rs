//! 3D from a flat 2D video (an experiment): a depth model run on a few of
//! its frames a second, and each eye shown the picture shifted by it.
//!
//! A pass with the eye passes' own bindings (`fs_depth_input`) draws a frame
//! small; read back, it goes to a thread of its own, which runs the model
//! (`libfpdepth.so`, ncnn on a Vulkan device of its own that yields to this
//! one) and works out where each eye reads every point from
//! ([`crate::depth_map`]). That takes about 50 ms, so the frames drawn are
//! ones still waiting to be shown, where the decoder's buffers can be read;
//! by the time one is shown its shifts are there, and the eye passes read
//! them as one more texture.

use crate::depth_map::{self, Apart, HEIGHT, Tidy, WIDTH};
use crate::gpu::Gpu;
use crate::mem::{self, Buffer, Image};
use crate::params::SceneParams;
use crate::pipeline::{self, Depth, PipelineDesc, ShadingRate};
use crate::{Error, Result};
use ash::vk;
use fp_media::VideoFrame;
use gpu_allocator::MemoryLocation;
use std::collections::VecDeque;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::mpsc::{Receiver, Sender, SyncSender, TryRecvError, channel, sync_channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// The most depth pictures made a second of video, so a 60 fps one gets one
/// every other frame.
const RATE: f64 = 31.0;
/// How long a frame's shifts take to make before any have been, seconds.
const TAKES: f64 = 0.08;
/// A frame shown this long is a still one: paused, or stalled.
const STILL: f64 = 0.25;
/// Shifts made for a frame this far from the one shown, seconds, don't fit it.
const NEAR: f64 = 0.35;
/// Depth pictures drawn or being worked on at a time: one read back while
/// another is with the model. More would only wait, and be late.
const AT_ONCE: usize = 2;
/// Made shifts kept: the shown frame's and those of the ones waiting.
const KEPT: usize = 8;
/// How long the depth takes to grow when it starts, seconds.
const GROW: f32 = 0.4;
/// The model's work is cut into this many pieces, between which the headset's
/// own drawing gets the GPU.
const SLICES: c_int = 2;
/// Degrees at which the depth is made half as often, and not at all: the
/// headset switches itself off not far above.
const WARM: i32 = 95;
const HOT: i32 = 102;
const LOG_EVERY: Duration = Duration::from_secs(10);

const INPUT: vk::Format = vk::Format::R8G8B8A8_UNORM;
const SHIFTS: vk::Format = vk::Format::R16G16_SFLOAT;

/// A frame whose depth is wanted.
#[derive(Clone, Copy, Debug)]
struct Key {
    id: u64,
    pts: f64,
    apart: Apart,
    /// Counts the resets: what was asked for before one is dropped.
    epoch: u32,
}

/// A frame to draw for the model: one waiting to be shown, or the one shown.
pub(crate) struct Want {
    key: Key,
    pub ahead: Option<Arc<VideoFrame>>,
}

struct Job {
    key: Key,
    rgba: Vec<u8>,
}

struct Shifts {
    key: Key,
    texels: Vec<u32>,
    /// It starts a scene, so the ones before it don't fit the frames after.
    starts: bool,
    model_ms: f32,
    /// Shrinking the picture, steadying the depth, its edges, the shifts.
    rest_ms: [f32; 4],
}

type Open = unsafe extern "C" fn(
    *const c_char,
    *const c_char,
    c_int,
    c_int,
    c_int,
    c_int,
    c_int,
    *mut c_char,
    c_int,
) -> *mut c_void;
type Device = unsafe extern "C" fn(*const c_void) -> *const c_char;
type Run = unsafe extern "C" fn(*mut c_void, *const u8, *mut f32, *mut f32) -> c_int;
type Close = unsafe extern "C" fn(*mut c_void);

/// The depth model in `libfpdepth.so`.
struct Model {
    handle: *mut c_void,
    size: (usize, usize),
    run: Run,
    close: Close,
}

impl Model {
    fn open(dir: &Path, size: (usize, usize)) -> std::result::Result<Model, String> {
        let library = [dir.join("libfpdepth.so"), dir.join("../lib/libfpdepth.so")]
            .into_iter()
            .find(|p| p.is_file())
            .ok_or("libfpdepth.so is missing")?;
        let path = |ext: &str| {
            let file = dir.join(format!("zipdepth_{}x{}.ncnn.{ext}", size.0, size.1));
            CString::new(file.to_string_lossy().as_bytes()).map_err(|e| e.to_string())
        };
        let (param, bin) = (path("param")?, path("bin")?);
        let mut why = [0 as c_char; 256];
        let slices = std::env::var("FRAMEPLAYERX_DEPTH_SLICES")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(SLICES);
        // SAFETY: the library is ours, built with these signatures
        // (fpdepth.h), and is never unloaded, so what is taken from it stays
        // valid.
        unsafe {
            let lib = libloading::Library::new(&library).map_err(|e| e.to_string())?;
            let lib = Box::leak(Box::new(lib));
            let open: Open = *lib.get(b"fpd_open").map_err(|e| e.to_string())?;
            let device: Device = *lib.get(b"fpd_device").map_err(|e| e.to_string())?;
            let run: Run = *lib.get(b"fpd_run").map_err(|e| e.to_string())?;
            let close: Close = *lib.get(b"fpd_close").map_err(|e| e.to_string())?;
            let started = Instant::now();
            let handle = open(
                param.as_ptr(),
                bin.as_ptr(),
                size.0 as c_int,
                size.1 as c_int,
                1,
                4,
                slices,
                why.as_mut_ptr(),
                why.len() as c_int,
            );
            if handle.is_null() {
                return Err(CStr::from_ptr(why.as_ptr()).to_string_lossy().into_owned());
            }
            log::info!(
                "3D from 2D: {}x{} depth on {}, ready in {:.1} s",
                size.0,
                size.1,
                CStr::from_ptr(device(handle)).to_string_lossy(),
                started.elapsed().as_secs_f32()
            );
            Ok(Model {
                handle,
                size,
                run,
                close,
            })
        }
    }

    /// The raw depth of `rgba` and how long it took, milliseconds.
    fn depth(&mut self, rgba: &[u8]) -> std::result::Result<(Vec<f32>, f32), c_int> {
        let points = self.size.0 * self.size.1;
        assert_eq!(rgba.len(), points * 4);
        let mut out = vec![0.0f32; points];
        let mut ms = 0.0;
        // SAFETY: the model reads and writes `size` points, which both have.
        let r = unsafe { (self.run)(self.handle, rgba.as_ptr(), out.as_mut_ptr(), &mut ms) };
        if r == 0 { Ok((out, ms)) } else { Err(r) }
    }
}

impl Drop for Model {
    fn drop(&mut self) {
        // SAFETY: opened by the same library and not used again.
        unsafe { (self.close)(self.handle) }
    }
}

/// The warmest of the headset's processor and GPU, degrees.
fn temperature() -> Option<i32> {
    let zones = std::fs::read_dir("/sys/class/thermal").ok()?;
    zones
        .flatten()
        .filter_map(|z| {
            let kind = std::fs::read_to_string(z.path().join("type")).ok()?;
            (kind.starts_with("cpu") || kind.starts_with("gpu"))
                .then(|| std::fs::read_to_string(z.path().join("temp")).ok())
                .flatten()?
                .trim()
                .parse::<i32>()
                .ok()
        })
        .max()
        .map(|t| t / 1000)
}

/// The thread the depth is made on.
struct Engine {
    jobs: Option<SyncSender<Job>>,
    made: Receiver<Shifts>,
    warmth: Arc<AtomicI32>,
    thread: Option<JoinHandle<()>>,
}

impl Engine {
    fn start(dir: PathBuf, size: (usize, usize)) -> std::io::Result<Engine> {
        let (jobs, todo) = sync_channel::<Job>(AT_ONCE);
        let (done, made) = channel();
        let warmth = Arc::new(AtomicI32::new(0));
        let felt = warmth.clone();
        let thread = std::thread::Builder::new()
            .name("depth".into())
            .spawn(move || match Model::open(&dir, size) {
                Ok(model) => work(model, &todo, &done, &felt),
                Err(e) => log::warn!("3D from 2D unavailable: {e} ({})", dir.display()),
            })?;
        Ok(Engine {
            jobs: Some(jobs),
            made,
            warmth,
            thread: Some(thread),
        })
    }

    /// Lets the thread end, waiting for it when `wait`.
    fn stop(mut self, wait: bool) {
        self.jobs = None;
        if let Some(t) = self.thread.take().filter(|_| wait) {
            let _ = t.join();
        }
    }
}

/// A model's answer, on its way to being made into shifts.
struct Raw {
    job: Job,
    small: Vec<u8>,
    raw: Vec<f32>,
    model_ms: f32,
    /// How long [`depth_map::shrink`] took.
    shrink_ms: f32,
}

fn ms(since: Instant) -> f32 {
    since.elapsed().as_secs_f32() * 1000.0
}

/// Runs the model, while a thread beside it makes the shifts from what it
/// said of the picture before.
fn work(mut model: Model, todo: &Receiver<Job>, done: &Sender<Shifts>, warmth: &AtomicI32) {
    let size = model.size;
    let (answers, answered) = sync_channel::<Raw>(1);
    std::thread::scope(|s| {
        s.spawn(move || finish(size, &answered, done));
        let mut felt: Option<Instant> = None;
        while let Ok(job) = todo.recv() {
            if felt.is_none_or(|t| t.elapsed() > Duration::from_secs(3)) {
                felt = Some(Instant::now());
                warmth.store(temperature().unwrap_or(0), Ordering::Relaxed);
            }
            let started = Instant::now();
            let small = depth_map::shrink(&job.rgba, size);
            let shrink_ms = ms(started);
            let (raw, model_ms) = match model.depth(&small) {
                Ok(d) => d,
                Err(e) => {
                    log::warn!("3D from 2D stopped: the depth model failed ({e})");
                    break;
                }
            };
            let raw = Raw {
                job,
                small,
                raw,
                model_ms,
                shrink_ms,
            };
            if answers.send(raw).is_err() {
                break;
            }
        }
        drop(answers);
    });
}

fn finish(size: (usize, usize), answered: &Receiver<Raw>, done: &Sender<Shifts>) {
    let mut tidy = Tidy::default();
    let mut epoch = 0;
    while let Ok(r) = answered.recv() {
        let key = r.job.key;
        if key.epoch != epoch {
            (tidy, epoch) = (Tidy::default(), key.epoch);
        }
        let started = Instant::now();
        let (depth, starts) = tidy.frame(&r.raw, &r.small, size, key.pts);
        let tidy_ms = ms(started);
        let started = Instant::now();
        let depth = depth_map::enlarge(&depth, &r.small, size, &r.job.rgba);
        let edges_ms = ms(started);
        let started = Instant::now();
        let texels = depth_map::shifts(&depth, key.apart);
        let made = Shifts {
            key,
            texels,
            starts,
            model_ms: r.model_ms,
            rest_ms: [r.shrink_ms, tidy_ms, edges_ms, ms(started)],
        };
        if done.send(made).is_err() {
            return;
        }
    }
}

/// What happened since the last line in the log.
#[derive(Default)]
struct Tally {
    since: Option<Instant>,
    made: u32,
    model_ms: f32,
    rest_ms: [f32; 4],
    slowest_ms: f32,
    /// From drawing a frame to having its shifts, seconds.
    took: f64,
    /// Video frames first shown with shifts of their own, a neighbour's and
    /// none.
    own: u32,
    near: u32,
    none: u32,
}

impl Tally {
    fn log(&mut self, now: Instant, warmth: i32) {
        let since = *self.since.get_or_insert(now);
        let secs = now.saturating_duration_since(since);
        if secs < LOG_EVERY {
            return;
        }
        let n = self.made.max(1) as f32;
        let [shrink, tidy, edges, shifts] = self.rest_ms.map(|v| v / n);
        log::info!(
            "3D from 2D: {:.1} a second, model {:.1} ms (longest {:.1}), \
             then {:.1} ms ({shrink:.1} + {tidy:.1} + {edges:.1} + {shifts:.1}); \
             {:.0} ms from picture to shifts; \
             video frames with their own {}, a neighbour's {}, none {}; {warmth}°C",
            self.made as f32 / secs.as_secs_f32(),
            self.model_ms / n,
            self.slowest_ms,
            shrink + tidy + edges + shifts,
            self.took / f64::from(self.made.max(1)) * 1000.0,
            self.own,
            self.near,
            self.none,
        );
        *self = Tally {
            since: Some(now),
            ..Default::default()
        };
    }
}

#[derive(Clone, Copy)]
struct Showing {
    id: u64,
    pts: f64,
    since: Instant,
}

pub(crate) struct Depth3d {
    dir: Option<PathBuf>,
    size: (usize, usize),
    strength: f32,
    /// How wide the whole picture is and how far away, metres.
    width: f32,
    distance: f32,
    engine: Option<Engine>,
    pass: Option<Pass>,
    failed: bool,
    epoch: u32,
    upcoming: Vec<Arc<VideoFrame>>,
    showing: Option<Showing>,
    /// What was asked for lately, newest last, and how much isn't back.
    asked: VecDeque<(Key, Instant)>,
    waiting: usize,
    /// How long a frame's shifts take, from drawing it, seconds.
    takes: f64,
    /// Shifts by when they were made.
    made: VecDeque<(u64, Shifts)>,
    count: u64,
    /// The shifts the eye passes read this frame, and how much of them.
    current: Option<u64>,
    amount: f32,
    stepped: Option<Instant>,
    tally: Tally,
}

impl Default for Depth3d {
    fn default() -> Self {
        // For trying it out: another folder, and a smaller model.
        let dir = std::env::var_os("FRAMEPLAYERX_DEPTH_DIR")
            .map(PathBuf::from)
            .or_else(|| Some(std::env::current_exe().ok()?.parent()?.join("depth")));
        let size = match std::env::var("FRAMEPLAYERX_DEPTH_SIZE").as_deref() {
            Ok("512x288") => (512, 288),
            Ok("320x192") => (320, 192),
            _ => (384, 224),
        };
        Depth3d {
            dir,
            size,
            strength: 0.0,
            width: 6.0,
            distance: 4.0,
            takes: TAKES,
            engine: None,
            pass: None,
            failed: false,
            epoch: 0,
            upcoming: Vec::new(),
            showing: None,
            asked: VecDeque::new(),
            waiting: 0,
            made: VecDeque::new(),
            count: 0,
            current: None,
            amount: 0.0,
            stepped: None,
            tally: Tally::default(),
        }
    }
}

impl Depth3d {
    /// The frames waiting to be shown after this one that can be read already,
    /// soonest first.
    pub fn set_upcoming(&mut self, frames: Vec<Arc<VideoFrame>>) {
        self.upcoming = frames;
    }

    /// Whether it is on, which holds the frames that wait.
    pub fn is_on(&self) -> bool {
        self.engine.is_some()
    }

    /// Forgets the depth made, for another video.
    pub fn reset(&mut self) {
        self.epoch += 1;
        self.asked.clear();
        self.waiting = 0;
        self.made.clear();
        self.showing = None;
        self.current = None;
        self.amount = 0.0;
        if let Some(pass) = &mut self.pass {
            for s in &mut pass.slots {
                s.pending = None;
            }
        }
    }

    pub fn turn_off(&mut self) {
        if let Some(e) = self.engine.take() {
            e.stop(false);
            self.reset();
        }
        self.upcoming.clear();
        self.stepped = None;
    }

    fn apart(&self) -> Apart {
        Apart::new(self.strength, self.width, self.distance)
    }

    /// Hands the picture drawn in `slot` to the model, once its fence has
    /// signalled.
    pub fn read(&mut self, slot: usize) {
        let Some((key, rgba)) = self.pass.as_mut().and_then(|p| p.take(slot)) else {
            return;
        };
        let sent = self
            .engine
            .as_ref()
            .and_then(|e| e.jobs.as_ref())
            .is_some_and(|j| j.try_send(Job { key, rgba }).is_ok());
        if !sent {
            self.waiting = self.waiting.saturating_sub(1);
        }
    }

    /// Gets the shifts for the video frame `shown` ready for the eye passes
    /// of `slot`, `strength` (0 to 2) deep. True when [`Self::view`] is
    /// another than before.
    #[allow(clippy::too_many_arguments)]
    pub fn step(
        &mut self,
        gpu: &Gpu,
        cmd: vk::CommandBuffer,
        slot: usize,
        slots: usize,
        layouts: (vk::PipelineLayout, Option<vk::PipelineLayout>),
        strength: f32,
        shown: (u64, f64),
        now: Instant,
    ) -> bool {
        self.strength = strength;
        if self.failed {
            return false;
        }
        if self.engine.is_none()
            && let Err(e) = self.start(gpu, layouts, slots)
        {
            log::warn!("3D from 2D unavailable: {e}");
            self.failed = true;
            return false;
        }
        self.collect();
        let (id, pts) = shown;
        let new = self.showing.is_none_or(|s| s.id != id);
        if new {
            self.showing = Some(Showing {
                id,
                pts,
                since: now,
            });
        }
        // The nearest in time, of this scene if there is one.
        let fits = self
            .made
            .iter()
            .filter(|(_, s)| (s.key.pts - pts).abs() < NEAR)
            .map(|(n, s)| {
                if s.key.id == id {
                    return (0.0, *n);
                }
                let (from, to) = (pts.min(s.key.pts), pts.max(s.key.pts));
                let other_scene = self
                    .made
                    .iter()
                    .any(|(_, c)| c.starts && c.key.pts > from && c.key.pts <= to);
                let off = (s.key.pts - pts).abs().max(1e-6);
                (off + if other_scene { NEAR } else { 0.0 }, *n)
            })
            .min_by(|a, b| a.0.total_cmp(&b.0));
        if new {
            match fits {
                Some((0.0, _)) => self.tally.own += 1,
                Some(_) => self.tally.near += 1,
                None => self.tally.none += 1,
            }
        }
        self.current = fits.map(|(_, n)| n);
        let dt = self
            .stepped
            .replace(now)
            .map_or(0.0, |t| now.saturating_duration_since(t).as_secs_f32());
        // A gap too short to notice doesn't start it over.
        self.amount = match self.current {
            Some(_) => (self.amount + dt / GROW).min(1.0),
            None => (self.amount - dt / GROW).max(0.0),
        };
        let warmth = self
            .engine
            .as_ref()
            .map_or(0, |e| e.warmth.load(Ordering::Relaxed));
        self.tally.log(now, warmth);
        let Some(pass) = self.pass.as_mut() else {
            return false;
        };
        let texels = self
            .current
            .and_then(|n| self.made.iter().find(|(m, _)| *m == n));
        texels.is_some_and(|(n, s)| pass.upload(gpu, cmd, slot, *n, &s.texels))
    }

    fn start(
        &mut self,
        gpu: &Gpu,
        layouts: (vk::PipelineLayout, Option<vk::PipelineLayout>),
        slots: usize,
    ) -> Result<()> {
        if self.pass.is_none() {
            self.pass = Some(Pass::new(gpu, layouts, slots)?);
        }
        let dir = self
            .dir
            .clone()
            .ok_or_else(|| Error::Unsupported("no folder for the depth model".into()))?;
        let engine = Engine::start(dir, self.size)
            .map_err(|e| Error::Unsupported(format!("no depth thread: {e}")))?;
        self.engine = Some(engine);
        Ok(())
    }

    /// Takes in the shifts made since the last time.
    fn collect(&mut self) {
        loop {
            let Some(engine) = self.engine.as_ref() else {
                return;
            };
            match engine.made.try_recv() {
                Ok(s) => {
                    let since = self.asked.iter().rev().find(|(k, _)| k.id == s.key.id);
                    if let Some((_, at)) = since {
                        let took = at.elapsed().as_secs_f64();
                        self.tally.took += took;
                        self.takes += (took.min(0.4) - self.takes) * 0.15;
                    }
                    self.tally.made += 1;
                    self.tally.model_ms += s.model_ms;
                    for (sum, v) in self.tally.rest_ms.iter_mut().zip(s.rest_ms) {
                        *sum += v;
                    }
                    self.tally.slowest_ms = self.tally.slowest_ms.max(s.model_ms);
                    if s.key.epoch != self.epoch {
                        continue;
                    }
                    self.waiting = self.waiting.saturating_sub(1);
                    self.count += 1;
                    self.made.retain(|(_, m)| m.key.id != s.key.id);
                    self.made.push_back((self.count, s));
                    if self.made.len() > KEPT {
                        self.made.pop_front();
                    }
                }
                Err(TryRecvError::Empty) => return,
                // It has said why.
                Err(TryRecvError::Disconnected) => {
                    self.turn_off();
                    self.failed = true;
                    return;
                }
            }
        }
    }

    /// Gives `p` the depth's part of the eye passes.
    /// `distance` is how far its screen is from the eyes, metres.
    pub fn apply(&mut self, p: &mut SceneParams, distance: f32) {
        self.distance = distance.clamp(0.3, 40.0);
        self.width = p.screen.x * p.fill.x / (1.0 - 2.0 * p.crop.x).max(0.1);
        if let Some(n) = self.current {
            p.depth3d.x = self.amount;
            // Other shifts are another picture (`Shows::differs`).
            p.depth3d.y = (n % 65_536) as f32;
        }
    }

    /// The frame to draw for the model now, if there is one.
    pub fn due(&self, now: Instant) -> Option<Want> {
        let engine = self.engine.as_ref()?;
        let showing = self.showing?;
        let warmth = engine.warmth.load(Ordering::Relaxed);
        if self.waiting >= AT_ONCE || warmth >= HOT {
            return None;
        }
        let apart = self.apart();
        let key = |id, pts| Key {
            id,
            pts,
            apart,
            epoch: self.epoch,
        };
        let gap = 1.0 / RATE * if warmth >= WARM { 2.0 } else { 1.0 };
        let same = |k: &Key, id| k.id == id && k.apart.close_to(apart);
        let covered = |id, pts: f64| {
            self.asked
                .iter()
                .any(|(k, _)| same(k, id) || (k.id != id && (k.pts - pts).abs() < gap * 0.95))
        };
        let this = Want {
            key: key(showing.id, showing.pts),
            ahead: None,
        };
        let on_screen = now.saturating_duration_since(showing.since).as_secs_f64();
        if on_screen > STILL {
            return (!self.asked.iter().any(|(k, _)| same(k, showing.id))).then_some(this);
        }
        if self.upcoming.is_empty() {
            return (!covered(showing.id, showing.pts)).then_some(this);
        }
        // The soonest that will have its shifts in time, else the last there is.
        let mut open = self.upcoming.iter().filter(|f| !covered(f.id, f.pts));
        let in_time = |f: &&Arc<VideoFrame>| f.pts - showing.pts - on_screen >= self.takes;
        let f = open.clone().find(in_time).or_else(|| open.next_back())?;
        Some(Want {
            key: key(f.id, f.pts),
            ahead: Some(f.clone()),
        })
    }

    /// Draws `want` into `slot` for the model, `bind` binding the pipeline it
    /// is given with that frame's descriptors.
    pub fn record(
        &mut self,
        gpu: &Gpu,
        cmd: vk::CommandBuffer,
        slot: usize,
        want: &Want,
        tp10: bool,
        bind: impl FnOnce(vk::Pipeline),
    ) {
        let Some(pass) = self.pass.as_mut() else {
            return;
        };
        if pass.record(gpu, cmd, slot, want.key, tp10, bind) {
            self.waiting += 1;
            self.asked.push_back((want.key, Instant::now()));
            if self.asked.len() > 32 {
                self.asked.pop_front();
            }
        }
    }

    /// The shifts `slot`'s eye passes read, once there have been any.
    pub fn view(&self, slot: usize) -> Option<vk::ImageView> {
        let s = self.pass.as_ref()?.slots.get(slot)?;
        s.holds.map(|_| s.shifts.level0)
    }

    pub fn destroy(&mut self, gpu: &Gpu) {
        if let Some(e) = self.engine.take() {
            e.stop(true);
        }
        if let Some(mut p) = self.pass.take() {
            p.destroy(gpu);
        }
    }
}

struct PassSlot {
    target: Image,
    readback: Buffer,
    pending: Option<Key>,
    shifts: Image,
    staging: Buffer,
    /// Which shifts are in it.
    holds: Option<u64>,
}

/// Draws the model's pictures and holds the shifts, for each frame slot.
struct Pass {
    planar: vk::Pipeline,
    tp10: vk::Pipeline,
    slots: Vec<PassSlot>,
}

impl Pass {
    fn new(
        gpu: &Gpu,
        layouts: (vk::PipelineLayout, Option<vk::PipelineLayout>),
        slots: usize,
    ) -> Result<Pass> {
        let mut pass = Pass {
            planar: vk::Pipeline::null(),
            tp10: vk::Pipeline::null(),
            slots: Vec::new(),
        };
        if let Err(e) = pass.create(gpu, layouts, slots) {
            pass.destroy(gpu);
            return Err(e);
        }
        Ok(pass)
    }

    fn create(
        &mut self,
        gpu: &Gpu,
        (planar, tp10): (vk::PipelineLayout, Option<vk::PipelineLayout>),
        slots: usize,
    ) -> Result<()> {
        let make = |layout, tp10: bool| {
            pipeline::create(
                gpu,
                &PipelineDesc {
                    spv: if tp10 {
                        crate::SCENE_TP10_SPV
                    } else {
                        crate::SCENE_SPV
                    },
                    fragment: c"fs_depth_input",
                    layout,
                    color_format: INPUT,
                    depth: Depth::None,
                    vertex_stride: 0,
                    instance_stride: 0,
                    attributes: &[],
                    blend: false,
                    descriptor_buffer: tp10,
                    shading_rate: ShadingRate::Unused,
                },
            )
        };
        self.planar = make(planar, false)?;
        if let Some(layout) = tp10 {
            self.tp10 = make(layout, true)?;
        }
        let (w, h) = (WIDTH as u32, HEIGHT as u32);
        for _ in 0..slots {
            // Dropped half made only when out of memory, which ends the try.
            self.slots.push(PassSlot {
                target: Image::new(
                    gpu,
                    w,
                    h,
                    &[INPUT],
                    vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC,
                    1,
                    "depth input",
                )?,
                readback: Buffer::new(
                    gpu,
                    u64::from(w * h * 4),
                    vk::BufferUsageFlags::TRANSFER_DST,
                    MemoryLocation::GpuToCpu,
                    "depth input readback",
                )?,
                pending: None,
                shifts: Image::new(
                    gpu,
                    WIDTH as u32,
                    HEIGHT as u32,
                    &[SHIFTS],
                    vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST,
                    1,
                    "depth shifts",
                )?,
                staging: Buffer::new(
                    gpu,
                    (WIDTH * HEIGHT * 4) as u64,
                    vk::BufferUsageFlags::TRANSFER_SRC,
                    MemoryLocation::CpuToGpu,
                    "depth shifts upload",
                )?,
                holds: None,
            });
        }
        Ok(())
    }

    /// Copies shifts number `n` into `slot`, unless it holds them. True when
    /// they are its first.
    fn upload(
        &mut self,
        gpu: &Gpu,
        cmd: vk::CommandBuffer,
        slot: usize,
        n: u64,
        texels: &[u32],
    ) -> bool {
        let Some(s) = self.slots.get_mut(slot) else {
            return false;
        };
        if s.holds == Some(n) {
            return false;
        }
        let bytes: &[u8] = bytemuck::cast_slice(texels);
        s.staging.bytes()[..bytes.len()].copy_from_slice(bytes);
        let image = s.shifts.image;
        mem::barrier(
            gpu,
            cmd,
            image,
            mem::range(0, 1),
            vk::ImageLayout::UNDEFINED,
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            mem::TOP,
            mem::TRANSFER_WRITE,
        );
        // SAFETY: the slot's last submission has finished, and the buffer
        // holds the whole image.
        unsafe {
            gpu.device.cmd_copy_buffer_to_image(
                cmd,
                s.staging.buffer,
                image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &[whole(s.shifts.extent)],
            );
        }
        mem::barrier(
            gpu,
            cmd,
            image,
            mem::range(0, 1),
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            mem::TRANSFER_WRITE,
            mem::SHADER_READ,
        );
        s.holds.replace(n).is_none()
    }

    fn record(
        &mut self,
        gpu: &Gpu,
        cmd: vk::CommandBuffer,
        slot: usize,
        key: Key,
        tp10: bool,
        bind: impl FnOnce(vk::Pipeline),
    ) -> bool {
        let pipeline = if tp10 { self.tp10 } else { self.planar };
        let Some(s) = self.slots.get_mut(slot) else {
            return false;
        };
        if pipeline == vk::Pipeline::null() {
            return false;
        }
        let image = &s.target;
        mem::barrier(
            gpu,
            cmd,
            image.image,
            mem::range(0, 1),
            vk::ImageLayout::UNDEFINED,
            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            mem::TOP,
            mem::COLOR_WRITE,
        );
        let attachment = [vk::RenderingAttachmentInfo::default()
            .image_view(image.level0)
            .image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
            .load_op(vk::AttachmentLoadOp::DONT_CARE)
            .store_op(vk::AttachmentStoreOp::STORE)];
        let area = vk::Rect2D {
            offset: vk::Offset2D::default(),
            extent: image.extent,
        };
        let d = &gpu.device;
        // SAFETY: recording into the slot's command buffer, whose last
        // submission has finished; `bind`'s descriptors name planes readable
        // by the fragment shader.
        unsafe {
            d.cmd_begin_rendering(
                cmd,
                &vk::RenderingInfo::default()
                    .render_area(area)
                    .layer_count(1)
                    .color_attachments(&attachment),
            );
            d.cmd_set_viewport(
                cmd,
                0,
                &[vk::Viewport {
                    width: image.extent.width as f32,
                    height: image.extent.height as f32,
                    max_depth: 1.0,
                    ..Default::default()
                }],
            );
            d.cmd_set_scissor(cmd, 0, &[area]);
            bind(pipeline);
            d.cmd_draw(cmd, 3, 1, 0, 0);
            d.cmd_end_rendering(cmd);
        }
        mem::barrier(
            gpu,
            cmd,
            image.image,
            mem::range(0, 1),
            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            mem::COLOR_WRITE,
            mem::TRANSFER_READ,
        );
        let to_host = [vk::BufferMemoryBarrier2::default()
            .buffer(s.readback.buffer)
            .size(vk::WHOLE_SIZE)
            .src_stage_mask(mem::TRANSFER_WRITE.0)
            .src_access_mask(mem::TRANSFER_WRITE.1)
            .dst_stage_mask(vk::PipelineStageFlags2::HOST)
            .dst_access_mask(vk::AccessFlags2::HOST_READ)];
        // SAFETY: the image is ready to copy and the buffer holds all of it.
        unsafe {
            d.cmd_copy_image_to_buffer(
                cmd,
                image.image,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                s.readback.buffer,
                &[whole(image.extent)],
            );
            d.cmd_pipeline_barrier2(
                cmd,
                &vk::DependencyInfo::default().buffer_memory_barriers(&to_host),
            );
        }
        s.pending = Some(key);
        true
    }

    fn take(&mut self, slot: usize) -> Option<(Key, Vec<u8>)> {
        let s = self.slots.get_mut(slot)?;
        let key = s.pending.take()?;
        let bytes = s.readback.bytes().get(..WIDTH * HEIGHT * 4)?;
        Some((key, bytes.to_vec()))
    }

    fn destroy(&mut self, gpu: &Gpu) {
        for mut s in self.slots.drain(..) {
            s.target.destroy(gpu);
            s.readback.destroy(gpu);
            s.shifts.destroy(gpu);
            s.staging.destroy(gpu);
        }
        // SAFETY: not in use (the renderer waits for the device), or never
        // used; nulls are ignored.
        unsafe {
            gpu.device.destroy_pipeline(self.planar, None);
            gpu.device.destroy_pipeline(self.tp10, None);
        }
    }
}

/// All of a one-layer image `extent` big, packed.
fn whole(extent: vk::Extent2D) -> vk::BufferImageCopy {
    vk::BufferImageCopy::default()
        .image_subresource(
            vk::ImageSubresourceLayers::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR)
                .layer_count(1),
        )
        .image_extent(vk::Extent3D {
            width: extent.width,
            height: extent.height,
            depth: 1,
        })
}
