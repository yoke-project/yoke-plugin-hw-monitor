//! The hw-monitor Plugin: the load on the machine — CPU, memory and pressure — on three streams, as a
//! snapshot when asked, and as two alarms when a threshold has held long enough.
//!
//! `proc.rs` reads /proc; this file is the Plugin around it: what it declares, the samples it publishes,
//! and what it does with an event of its Session. A stream is emitted only while the Core has it
//! activated, so the unit keeps the set of active streams and the main loop emits on each tick. Every
//! reading is also folded into its stream's history (`history.rs`), whether or not the stream flows.

use std::collections::HashSet;

use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use yoke_sdk::base::Error;
use yoke_sdk::plugin::{Capability, Declaration, Event, Object, Question, Stream};

pub mod history;
pub mod proc;

use history::{History, Refusal, Series};

pub const PLUGIN: &str = "com.yoke.hw-monitor";
pub const CPU: &str = "hw.cpu";
pub const MEMORY: &str = "hw.memory";
pub const PRESSURE: &str = "hw.pressure";
/// The latest readings, as one answer.
pub const SNAPSHOT: &str = "hw.snapshot";
/// A stream's recent history, as one answer.
pub const HISTORY: &str = "hw.history";
/// Available memory below its threshold for long enough.
pub const MEMORY_LOW: &str = "hw.memory.low";
/// The CPU above its threshold for long enough.
pub const CPU_SATURATED: &str = "hw.cpu.saturated";
/// The format every sample and answer states as `schema`.
pub const SCHEMA: u32 = 1;
/// How far a figure must come back past its threshold before an alarm is armed again, in points.
pub const HYSTERESIS: f32 = 3.0;

/// One stream per figure; a sample lost is replaced by the next one, a second later.
pub fn declaration() -> Declaration {
    let stream = |id: &str| Stream {
        id: id.into(),
        tolerates_loss: true,
        tolerates_reorder: false,
        ..Default::default()
    };
    let publish = |id: &str| Capability {
        name: format!("stream.{id}.publish"),
        governs: Object::Stream(id.into()),
    };
    let answer = |q: &str| Capability { name: format!("query.{q}.answer"), governs: Object::Query(q.into()) };
    let report = |o: &str| Capability { name: format!("event.{o}.report"), governs: Object::Occurrence(o.into()) };
    Declaration {
        id: PLUGIN.into(),
        streams: vec![stream(CPU), stream(MEMORY), stream(PRESSURE)],
        queries: vec![SNAPSHOT.into(), HISTORY.into()],
        occurrences: vec![MEMORY_LOW.into(), CPU_SATURATED.into()],
        capabilities: vec![
            publish(CPU),
            publish(MEMORY),
            publish(PRESSURE),
            answer(SNAPSHOT),
            answer(HISTORY),
            report(MEMORY_LOW),
            report(CPU_SATURATED),
        ],
        ..Default::default()
    }
}

/// What the application sets among the unit's arguments.
#[derive(Debug, Clone)]
pub struct Config {
    /// How often the machine is read.
    pub interval_ms: u64,
    /// `hw.memory.low` when available memory is below this share of the total.
    pub memory_low_percent: f32,
    /// `hw.cpu.saturated` when the aggregate usage is at or above this.
    pub cpu_saturated_percent: f32,
    /// How long a threshold must hold before its alarm is reported.
    pub for_seconds: u64,
    /// How far back each stream's history goes; 0 keeps none.
    pub history_seconds: u64,
    /// Whether the history keeps each core's usage beside the aggregate.
    pub history_cores: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            interval_ms: 1000,
            memory_low_percent: 10.0,
            cpu_saturated_percent: 95.0,
            for_seconds: 30,
            history_seconds: 6 * 3600,
            history_cores: false,
        }
    }
}

impl Config {
    /// `--interval-ms N`, `--memory-low-percent P`, `--cpu-saturated-percent P`, `--for-seconds N`,
    /// `--history-seconds N` and the flag `--history-cores`; anything else, or a value that does not read,
    /// leaves the default.
    pub fn from_args(args: impl IntoIterator<Item = String>) -> Self {
        let mut c = Config::default();
        let mut args = args.into_iter();
        while let Some(a) = args.next() {
            if a == "--history-cores" {
                c.history_cores = true;
                continue;
            }
            let value = args.next();
            let value = value.as_deref();
            match a.as_str() {
                "--interval-ms" => c.interval_ms = value.and_then(|v| v.parse().ok()).filter(|n| *n > 0).unwrap_or(c.interval_ms),
                "--memory-low-percent" => c.memory_low_percent = value.and_then(|v| v.parse().ok()).unwrap_or(c.memory_low_percent),
                "--cpu-saturated-percent" => c.cpu_saturated_percent = value.and_then(|v| v.parse().ok()).unwrap_or(c.cpu_saturated_percent),
                "--for-seconds" => c.for_seconds = value.and_then(|v| v.parse().ok()).unwrap_or(c.for_seconds),
                "--history-seconds" => c.history_seconds = value.and_then(|v| v.parse().ok()).unwrap_or(c.history_seconds),
                _ => {}
            }
        }
        c
    }

    /// How many readings in a row make the duration.
    fn readings(&self) -> u32 {
        (self.for_seconds * 1000).div_ceil(self.interval_ms).max(1) as u32
    }
}

/// One kind of the kernel's pressure (PSI), or that the kernel has none.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Psi {
    pub available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub some_avg10: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub some_avg60: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub full_avg10: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub full_avg60: Option<f64>,
}

/// The payload of `hw.pressure`, as JSON.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PressureSample {
    /// The load average over 1, 5 and 15 minutes, or nothing where it cannot be read.
    pub load: Option<[f64; 3]>,
    pub cpu: Psi,
    pub memory: Psi,
    pub io: Psi,
}

/// A pressure sample from the text of /proc/loadavg and of /proc/pressure/{cpu,memory,io}, each where read.
pub fn pressure_of(load: Option<&str>, cpu: Option<&str>, memory: Option<&str>, io: Option<&str>) -> PressureSample {
    let load = load.and_then(|l| {
        let v: Vec<f64> = l.split_whitespace().take(3).filter_map(|f| f.parse().ok()).collect();
        (v.len() == 3).then(|| [v[0], v[1], v[2]])
    });
    let psi = |text: Option<&str>| {
        let Some(text) = text else {
            return Psi { available: false, some_avg10: None, some_avg60: None, full_avg10: None, full_avg60: None };
        };
        let field = |kind: &str, key: &str| {
            text.lines()
                .find(|l| l.starts_with(kind))
                .and_then(|l| l.split_whitespace().find_map(|kv| kv.strip_prefix(key).and_then(|v| v.parse().ok())))
        };
        Psi {
            available: true,
            some_avg10: field("some", "avg10="),
            some_avg60: field("some", "avg60="),
            full_avg10: field("full", "avg10="),
            full_avg60: field("full", "avg60="),
        }
    };
    PressureSample { load, cpu: psi(cpu), memory: psi(memory), io: psi(io) }
}

/// An alarm: reported once its condition has held for the readings it needs, and armed again only once the
/// figure has come back past its threshold by the hysteresis.
#[derive(Debug, Default)]
struct Alarm {
    held: u32,
    reported: bool,
}

impl Alarm {
    /// One reading: whether the condition holds, and whether it has cleared. True when it is to be reported.
    fn step(&mut self, holds: bool, cleared: bool, needed: u32) -> bool {
        if cleared {
            *self = Alarm::default();
            return false;
        }
        if !holds {
            self.held = 0;
            return false;
        }
        self.held += 1;
        if self.held >= needed && !self.reported {
            self.reported = true;
            return true;
        }
        false
    }
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// A sample with the format and the instant every payload states, and its sequence: the count of its
/// stream's readings in this life of the unit, emitted or not. An interface that subscribes late asks for
/// the snapshot, whose readings carry theirs, and drops what its stream brings at or below them.
fn stamped(sample: &impl Serialize, at_ms: u64, sequence: u64) -> Value {
    let mut v = serde_json::to_value(sample).unwrap_or(Value::Null);
    if let Value::Object(m) = &mut v {
        m.insert("schema".into(), json!(SCHEMA));
        m.insert("at_ms".into(), json!(at_ms));
        m.insert("sequence".into(), json!(sequence));
    }
    v
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CoreUsage {
    pub core_index: u32,
    pub usage_percent: f32,
    /// The core's clock now, as cpufreq reads it; absent where the kernel has no cpufreq.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frequency_mhz: Option<u32>,
}

/// The payload of `hw.cpu`, as JSON.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CpuSample {
    pub aggregate_usage_percent: f32,
    pub cores: Vec<CoreUsage>,
}

/// The payload of `hw.memory`, as JSON.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MemorySample {
    pub total_bytes: u64,
    pub available_bytes: u64,
    pub used_bytes: u64,
    pub free_bytes: u64,
    pub buffers_bytes: u64,
    pub cached_bytes: u64,
    pub usage_percent: f32,
    pub swap_total_bytes: u64,
    pub swap_free_bytes: u64,
    pub swap_used_bytes: u64,
}

/// Usage between two readings of /proc/stat; `None` for the first reading, which has nothing to compare.
pub fn cpu_sample(prev: &[proc::CoreStat], cur: &[proc::CoreStat]) -> Option<CpuSample> {
    if prev.is_empty() || prev.len() != cur.len() {
        return None;
    }
    let cores: Vec<CoreUsage> = cur
        .iter()
        .zip(prev)
        .map(|(c, p)| {
            let total = (c.busy_jiffies + c.idle_jiffies).saturating_sub(p.busy_jiffies + p.idle_jiffies);
            let busy = c.busy_jiffies.saturating_sub(p.busy_jiffies);
            let usage = if total == 0 { 0.0 } else { 100.0 * busy as f32 / total as f32 };
            CoreUsage { core_index: c.core_index, usage_percent: usage, frequency_mhz: None }
        })
        .collect();
    let aggregate = cores.iter().map(|c| c.usage_percent).sum::<f32>() / cores.len() as f32;
    Some(CpuSample { aggregate_usage_percent: aggregate, cores })
}

pub fn memory_sample(m: &proc::MemStat) -> MemorySample {
    let used = m.total_bytes.saturating_sub(m.available_bytes);
    MemorySample {
        total_bytes: m.total_bytes,
        available_bytes: m.available_bytes,
        used_bytes: used,
        free_bytes: m.free_bytes,
        buffers_bytes: m.buffers_bytes,
        cached_bytes: m.cached_bytes,
        usage_percent: if m.total_bytes == 0 { 0.0 } else { 100.0 * used as f32 / m.total_bytes as f32 },
        swap_total_bytes: m.swap_total_bytes,
        swap_free_bytes: m.swap_free_bytes,
        swap_used_bytes: m.swap_total_bytes.saturating_sub(m.swap_free_bytes),
    }
}

/// What the Plugin does on its Session, so a test can stand in for the Unit.
pub trait Acts {
    fn emit(&self, stream: &str, payload: Vec<u8>) -> impl Future<Output = Result<(), Error>>;
    fn answer(&self, _q: &Question, _payload: Vec<u8>) -> impl Future<Output = Result<(), Error>> {
        async { Ok(()) }
    }
    fn fail(&self, _q: &Question, _code: &str, _message: &str) -> impl Future<Output = Result<(), Error>> {
        async { Ok(()) }
    }
    fn report(&self, _occurrence: &str, _severity: u8, _line: &str) -> impl Future<Output = Result<(), Error>> {
        async { Ok(()) }
    }
}

impl Acts for yoke_sdk::plugin::Unit {
    async fn emit(&self, stream: &str, payload: Vec<u8>) -> Result<(), Error> {
        yoke_sdk::plugin::Unit::emit(self, stream, payload).await
    }
    async fn answer(&self, q: &Question, payload: Vec<u8>) -> Result<(), Error> {
        yoke_sdk::plugin::Unit::answer(self, q, payload).await
    }
    async fn fail(&self, q: &Question, code: &str, message: &str) -> Result<(), Error> {
        yoke_sdk::plugin::Unit::fail(self, &q.id, code, message).await
    }
    async fn report(&self, occurrence: &str, severity: u8, line: &str) -> Result<(), Error> {
        let severity = Some(yoke_sdk::plugin::Severity::of(severity));
        yoke_sdk::plugin::Unit::report(self, occurrence, severity, line, Vec::new()).await
    }
}

/// The streams the Core has activated, and the last CPU reading the next sample is measured against.
#[derive(Default)]
pub struct Monitor {
    config: Config,
    active: HashSet<String>,
    prev_cpu: Vec<proc::CoreStat>,
    /// Whether the last readings could all be made; a change is what the health says.
    failing: bool,
    /// The latest of each, stamped, for the snapshot.
    last_cpu: Option<Value>,
    last_memory: Option<Value>,
    last_pressure: Option<Value>,
    /// Each stream's count of readings so far, in this life of the unit.
    sequence_cpu: u64,
    sequence_memory: u64,
    sequence_pressure: u64,
    memory_low: Alarm,
    cpu_saturated: Alarm,
    /// Each stream's history, begun at its first reading where the application keeps one.
    history_cpu: Option<History>,
    history_memory: Option<History>,
    history_pressure: Option<History>,
}

/// What `hw.history` takes.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryInput {
    /// `hw.cpu`, `hw.memory` or `hw.pressure`.
    pub stream: String,
    /// The series wanted, by name; all when absent.
    #[serde(default)]
    pub series: Option<Vec<String>>,
    /// The span back from now; all that is kept when absent.
    #[serde(default)]
    pub seconds: Option<u64>,
    /// At most how many points a series.
    #[serde(default)]
    pub points: Option<usize>,
}

/// The series of `hw.cpu`: the aggregate, and each core's where the application asks for them.
fn cpu_series(cores: usize, with_cores: bool) -> Vec<Series> {
    let mut s = vec![Series::new("aggregate_usage_percent", Some("%"))];
    if with_cores {
        s.extend((0..cores).map(|i| Series::new(format!("cores.{i}.usage_percent"), Some("%"))));
    }
    s
}

fn memory_series() -> Vec<Series> {
    vec![
        Series::new("usage_percent", Some("%")),
        Series::new("available_bytes", Some("B")),
        Series::new("swap_used_bytes", Some("B")),
    ]
}

fn pressure_series() -> Vec<Series> {
    let mut s = vec![Series::new("load.0", None)];
    for kind in ["cpu", "memory", "io"] {
        for share in ["some_avg10", "full_avg10"] {
            s.push(Series::new(format!("{kind}.{share}"), Some("%")));
        }
    }
    s
}

fn pressure_values(p: &PressureSample) -> Vec<Option<f64>> {
    let mut v = vec![p.load.map(|l| l[0])];
    for psi in [&p.cpu, &p.memory, &p.io] {
        v.push(psi.some_avg10);
        v.push(psi.full_avg10);
    }
    v
}

impl Monitor {
    pub fn new(config: Config) -> Self {
        Monitor { config, ..Default::default() }
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    /// Answers `hw.snapshot` with the latest readings and `hw.history` with a stream's recent history;
    /// nothing else is declared.
    pub async fn ask(&self, u: &impl Acts, q: &Question) -> Result<(), Error> {
        if q.r#type == HISTORY {
            return match self.history(&q.payload, now_ms()) {
                Ok(v) => u.answer(q, v.to_string().into_bytes()).await,
                Err((code, message)) => u.fail(q, code, &message).await,
            };
        }
        if q.r#type != SNAPSHOT {
            return Ok(());
        }
        let answer = json!({
            "schema": SCHEMA,
            "at_ms": now_ms(),
            "cpu": self.last_cpu,
            "memory": self.last_memory,
            "pressure": self.last_pressure,
        });
        u.answer(q, answer.to_string().into_bytes()).await
    }

    /// The answer to `hw.history`, or the code and the message it is failed with.
    pub fn history(&self, payload: &[u8], now: u64) -> Result<Value, (&'static str, String)> {
        let payload = if payload.iter().all(u8::is_ascii_whitespace) { b"{}".as_slice() } else { payload };
        let i: HistoryInput = serde_json::from_slice(payload).map_err(|e| {
            let kind = match e.classify() {
                serde_json::error::Category::Data => "a field is missing, unknown or of the wrong type",
                _ => "it is not JSON",
            };
            ("invalid", format!("the payload is not what {HISTORY} takes: {kind}, at line {} column {}", e.line(), e.column()))
        })?;
        let kept = match i.stream.as_str() {
            CPU => &self.history_cpu,
            MEMORY => &self.history_memory,
            PRESSURE => &self.history_pressure,
            other => return Err(("not_found", format!("{other} is not a stream of {PLUGIN}: {CPU}, {MEMORY} or {PRESSURE}"))),
        };
        if self.config.history_seconds == 0 {
            return Err(("unsupported", "the application keeps no history: --history-seconds is 0".into()));
        }
        let Some(h) = kept else {
            // Nothing read yet: an empty history, at the sequence the stream is at.
            return Ok(json!({
                "schema": SCHEMA, "stream": i.stream, "sequence": 0, "since_ms": null,
                "step_ms": self.config.interval_ms, "series": [],
            }));
        };
        let mut v = h.answer(&i.stream, i.series.as_deref(), i.seconds, i.points, now).map_err(|r| match r {
            Refusal::Invalid(m) => ("invalid", m),
            Refusal::NotFound(m) => ("not_found", m),
        })?;
        v["schema"] = json!(SCHEMA);
        Ok(v)
    }

    /// A history of these series for one stream, where the application keeps one.
    fn begin(&self, series: Vec<Series>) -> Option<History> {
        let span_ms = self.config.history_seconds.saturating_mul(1000);
        (span_ms > 0).then(|| History::new(series, self.config.interval_ms, span_ms))
    }

    /// One pressure reading: kept for the snapshot and the history, and emitted where its stream flows.
    pub async fn tick_pressure(&mut self, u: &impl Acts, sample: PressureSample) -> Result<(), Error> {
        self.tick_pressure_at(u, sample, now_ms()).await
    }

    /// One pressure reading taken at `at`.
    pub async fn tick_pressure_at(&mut self, u: &impl Acts, sample: PressureSample, at: u64) -> Result<(), Error> {
        self.sequence_pressure += 1;
        if self.history_pressure.is_none() {
            self.history_pressure = self.begin(pressure_series());
        }
        if let Some(h) = &mut self.history_pressure {
            h.record(at, self.sequence_pressure, &pressure_values(&sample));
        }
        let v = stamped(&sample, at, self.sequence_pressure);
        self.last_pressure = Some(v.clone());
        if self.is_active(PRESSURE) {
            return u.emit(PRESSURE, v.to_string().into_bytes()).await;
        }
        Ok(())
    }

    /// Follows the Session: an activation adds a stream, a stop removes it. Nothing else is declared.
    pub fn handle(&mut self, event: &Event) {
        match event {
            Event::Activated(a) => {
                self.active.insert(a.stream.clone());
            }
            Event::Stopped { stream } => {
                self.active.remove(stream);
            }
            _ => {}
        }
    }

    pub fn is_active(&self, stream: &str) -> bool {
        self.active.contains(stream)
    }

    /// One tick: a sample on each active stream, from the readings given. The CPU reading is kept even
    /// when nothing is active, so the first sample after an activation is already a measurement.
    pub async fn tick(
        &mut self,
        u: &impl Acts,
        cpu: Option<Vec<proc::CoreStat>>,
        memory: Option<proc::MemStat>,
    ) -> Result<(), Error> {
        self.tick_at(u, cpu, memory, now_ms()).await
    }

    /// One tick whose readings were taken at `at`.
    pub async fn tick_at(
        &mut self,
        u: &impl Acts,
        cpu: Option<Vec<proc::CoreStat>>,
        memory: Option<proc::MemStat>,
        at: u64,
    ) -> Result<(), Error> {
        // Each stream on its own: one that cannot be emitted on costs the other nothing.
        let needed = self.config.readings();
        let mut first = Ok(());
        if let Some(cur) = cpu {
            let sample = cpu_sample(&self.prev_cpu, &cur);
            self.prev_cpu = cur;
            if let Some(mut sample) = sample {
                for c in &mut sample.cores {
                    c.frequency_mhz = proc::read_frequency_mhz(c.core_index);
                }
                self.sequence_cpu += 1;
                if self.history_cpu.is_none() {
                    self.history_cpu = self.begin(cpu_series(sample.cores.len(), self.config.history_cores));
                }
                if let Some(h) = &mut self.history_cpu {
                    let mut values = vec![Some(sample.aggregate_usage_percent as f64)];
                    if self.config.history_cores {
                        values.extend(sample.cores.iter().map(|c| Some(c.usage_percent as f64)));
                    }
                    h.record(at, self.sequence_cpu, &values);
                }
                let v = stamped(&sample, at, self.sequence_cpu);
                self.last_cpu = Some(v.clone());
                let limit = self.config.cpu_saturated_percent;
                let usage = sample.aggregate_usage_percent;
                if self.cpu_saturated.step(usage >= limit, usage < limit - HYSTERESIS, needed) {
                    let line = format!("the CPU at {usage:.0} % for {} s", self.config.for_seconds);
                    first = first.and(u.report(CPU_SATURATED, 30, &line).await);
                }
                if self.is_active(CPU) {
                    first = first.and(u.emit(CPU, v.to_string().into_bytes()).await);
                }
            }
        }
        if let Some(m) = memory {
            let sample = memory_sample(&m);
            self.sequence_memory += 1;
            if self.history_memory.is_none() {
                self.history_memory = self.begin(memory_series());
            }
            if let Some(h) = &mut self.history_memory {
                let values = [
                    Some(sample.usage_percent as f64),
                    Some(sample.available_bytes as f64),
                    Some(sample.swap_used_bytes as f64),
                ];
                h.record(at, self.sequence_memory, &values);
            }
            let v = stamped(&sample, at, self.sequence_memory);
            self.last_memory = Some(v.clone());
            let available = if m.total_bytes == 0 { 100.0 } else { 100.0 * m.available_bytes as f32 / m.total_bytes as f32 };
            let limit = self.config.memory_low_percent;
            if self.memory_low.step(available < limit, available >= limit + HYSTERESIS, needed) {
                let line = format!("{available:.0} % of memory available for {} s", self.config.for_seconds);
                first = first.and(u.report(MEMORY_LOW, 50, &line).await);
            }
            if self.is_active(MEMORY) {
                first = first.and(u.emit(MEMORY, v.to_string().into_bytes()).await);
            }
        }
        first
    }

    /// What the health should say after a tick whose readings went as given, where it changes: a reading
    /// that fails is said once, and so is a recovery.
    pub fn health(&mut self, cpu_read: bool, memory_read: bool) -> Option<(u8, String)> {
        let failing = !(cpu_read && memory_read);
        if failing == self.failing {
            return None;
        }
        self.failing = failing;
        if !failing {
            return Some((0, "reading /proc again".into()));
        }
        let what: Vec<&str> = [(cpu_read, "/proc/stat"), (memory_read, "/proc/meminfo")]
            .iter()
            .filter(|(ok, _)| !ok)
            .map(|(_, f)| *f)
            .collect();
        Some((50, format!("{} cannot be read", what.join(" and "))))
    }
}


