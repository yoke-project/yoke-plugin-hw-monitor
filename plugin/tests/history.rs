//! Version 0.6.0: each stream's recent history, in memory — every reading for fifteen minutes, then a
//! point a minute — joined to the live stream by its sequence.

use std::sync::Mutex;

use hw_monitor::history::{History, MAX_POINTS, Refusal, Series};
use hw_monitor::proc::{CoreStat, MemStat};
use hw_monitor::{Acts, Config, HISTORY, MEMORY, Monitor, pressure_of};
use serde_json::Value;
use yoke_sdk::base::Error;
use yoke_sdk::plugin::{Activated, Event, Question};

#[derive(Default)]
struct Rec {
    emitted: Mutex<Vec<(String, Value)>>,
    answered: Mutex<Vec<Value>>,
    failed: Mutex<Vec<(String, String)>>,
}

impl Acts for Rec {
    async fn emit(&self, stream: &str, payload: Vec<u8>) -> Result<(), Error> {
        self.emitted.lock().unwrap().push((stream.into(), serde_json::from_slice(&payload).unwrap()));
        Ok(())
    }
    async fn answer(&self, _q: &Question, payload: Vec<u8>) -> Result<(), Error> {
        self.answered.lock().unwrap().push(serde_json::from_slice(&payload).unwrap());
        Ok(())
    }
    async fn fail(&self, _q: &Question, code: &str, message: &str) -> Result<(), Error> {
        self.failed.lock().unwrap().push((code.into(), message.into()));
        Ok(())
    }
}

fn one() -> Vec<Series> {
    vec![Series::new("x", Some("%"))]
}

/// A history read every second for `span_s`, given `n` readings valued as their index.
fn filled(span_s: u64, n: u64) -> History {
    let mut h = History::new(one(), 1000, span_s * 1000);
    for i in 0..n {
        h.record(i * 1000, i + 1, &[Some(i as f64)]);
    }
    h
}

fn points(answer: &Value) -> Vec<Value> {
    answer["series"][0]["points"].as_array().unwrap().clone()
}

#[test]
fn every_reading_of_the_last_fifteen_minutes_then_a_point_a_minute() {
    let h = filled(1800, 1800);
    let a = h.answer("s", None, None, None, 1_799_000).unwrap();
    let p = points(&a);
    let fine: Vec<&Value> = p.iter().filter(|p| p.get("min").is_none()).collect();
    let coarse: Vec<&Value> = p.iter().filter(|p| p.get("min").is_some()).collect();
    assert_eq!(fine.len(), 900, "the last fifteen minutes, a reading a second");
    assert_eq!(fine[0]["at_ms"], 900_000);
    assert_eq!(coarse.len(), 15, "the fifteen minutes before, a point each");
    assert_eq!((coarse[0]["at_ms"].as_u64(), coarse[0]["value"].as_f64()), (Some(0), Some(29.5)));
    assert_eq!((coarse[0]["min"].as_f64(), coarse[0]["max"].as_f64()), (Some(0.0), Some(59.0)));
    assert_eq!(a["sequence"], 1800, "the sequence of the last reading folded in");
    assert_eq!(a["since_ms"], 0);
    assert_eq!(a["step_ms"], 1000);
    let at: Vec<u64> = p.iter().map(|p| p["at_ms"].as_u64().unwrap()).collect();
    assert!(at.windows(2).all(|w| w[0] < w[1]), "oldest first, nothing twice");
}

#[test]
fn the_minute_being_gathered_is_answered_too() {
    // 15 minutes and 30 seconds: the oldest 30 readings have left the fine tier and wait in their minute.
    let h = filled(3600, 930);
    let p = points(&h.answer("s", None, None, None, 929_000).unwrap());
    assert_eq!(p.len(), 901);
    assert_eq!((p[0]["value"].as_f64(), p[0]["min"].as_f64(), p[0]["max"].as_f64()), (Some(14.5), Some(0.0), Some(29.0)));
    assert_eq!(p[1]["at_ms"], 30_000, "and the fine tier goes on from the next reading");
}

#[test]
fn nothing_is_kept_past_the_span() {
    let h = filled(20 * 60, 3 * 3600);
    let a = h.answer("s", None, None, None, 3 * 3600 * 1000).unwrap();
    let coarse = points(&a).iter().filter(|p| p.get("min").is_some()).count();
    assert!(coarse <= 6, "five minutes past the fine tier, and the one being gathered: {coarse}");
    assert!(a["since_ms"].as_u64().unwrap() >= (3 * 3600 - 21 * 60) * 1000);
}

#[test]
fn a_span_asked_for_and_fewer_points() {
    let h = filled(1800, 1800);
    let last = h.answer("s", None, Some(60), None, 1_799_000).unwrap();
    assert_eq!(points(&last).len(), 61, "the readings of the last minute, both ends included");
    let ten = points(&h.answer("s", None, None, Some(10), 1_799_000).unwrap());
    assert_eq!(ten.len(), 10);
    assert!(ten.iter().all(|p| p.get("min").is_some()), "a folded point says its minimum and maximum");
    // Ten equal lengths of time, three minutes each: the first holds three minutes of the coarse tier,
    // the last the readings of its own three minutes, 1620 to 1799.
    assert_eq!((ten[0]["value"].as_f64(), ten[0]["min"].as_f64(), ten[0]["max"].as_f64()), (Some(89.5), Some(0.0), Some(179.0)));
    assert_eq!((ten[9]["value"].as_f64(), ten[9]["min"].as_f64(), ten[9]["max"].as_f64()), (Some(1709.5), Some(1620.0), Some(1799.0)));
    let at: Vec<u64> = ten.iter().map(|p| p["at_ms"].as_u64().unwrap()).collect();
    assert_eq!(at, (0..10).map(|j| j * 180_000).collect::<Vec<_>>());
}

#[test]
fn a_reading_with_no_value_is_left_out() {
    let mut h = History::new(vec![Series::new("a", None), Series::new("b", None)], 1000, 600_000);
    h.record(0, 1, &[Some(1.0), None]);
    h.record(1000, 2, &[Some(2.0), Some(5.0)]);
    let a = h.answer("s", Some(&["b".to_string()]), None, None, 1000).unwrap();
    assert_eq!(a["series"].as_array().unwrap().len(), 1);
    assert_eq!(points(&a).len(), 1);
}

#[test]
fn what_cannot_be_answered_is_refused() {
    let h = filled(60, 10);
    assert!(matches!(h.answer("s", Some(&["y".to_string()]), None, None, 0), Err(Refusal::NotFound(_))));
    assert!(matches!(h.answer("s", None, None, Some(1), 0), Err(Refusal::Invalid(_))));
    assert!(matches!(h.answer("s", None, Some(0), None, 0), Err(Refusal::Invalid(_))));
}

#[test]
fn six_hours_of_sixty_four_cores_stay_within_one_answer() {
    let series: Vec<Series> = (0..65).map(|i| Series::new(format!("s{i}"), Some("%"))).collect();
    let mut h = History::new(series, 1000, 6 * 3600 * 1000);
    let values: Vec<Option<f64>> = (0..65).map(|i| Some(33.333 + i as f64)).collect();
    for i in 0..6 * 3600u64 {
        h.record(i * 1000, i + 1, &values);
    }
    let a = h.answer("hw.cpu", None, None, None, 6 * 3600 * 1000).unwrap();
    let total: usize = a["series"].as_array().unwrap().iter().map(|s| s["points"].as_array().unwrap().len()).sum();
    assert!(total <= MAX_POINTS, "{total} points");
    let bytes = a.to_string().len();
    assert!(bytes < 1 << 20, "an answer carries at most 1 MiB: {bytes}");
}

fn mem(available: u64) -> MemStat {
    MemStat { total_bytes: 1000, available_bytes: available, free_bytes: 0, buffers_bytes: 0, cached_bytes: 0, swap_total_bytes: 0, swap_free_bytes: 0 }
}

fn core(busy: u64) -> Vec<CoreStat> {
    vec![CoreStat { core_index: 0, busy_jiffies: busy, idle_jiffies: busy }, CoreStat { core_index: 1, busy_jiffies: 0, idle_jiffies: busy }]
}

fn ask(payload: &str) -> Question {
    Question { id: "q".into(), r#type: HISTORY.into(), payload: payload.as_bytes().to_vec() }
}

#[tokio::test]
async fn a_late_interface_joins_the_history_and_the_stream_without_a_gap() {
    let rec = Rec::default();
    let mut m = Monitor::new(Config::default());
    // Read for a while before anyone watches.
    for i in 0..5u64 {
        m.tick_at(&rec, Some(core(i * 10)), Some(mem(500 - i)), i * 1000).await.unwrap();
    }
    // The interface subscribes; a reading flows before its question is answered, two after.
    m.handle(&Event::Activated(Activated { stream: MEMORY.into(), transport: "shared".into(), address: String::new() }));
    m.tick_at(&rec, Some(core(50)), Some(mem(495)), 5000).await.unwrap();
    m.ask(&rec, &ask(r#"{"stream":"hw.memory","series":["available_bytes"]}"#)).await.unwrap();
    m.tick_at(&rec, Some(core(60)), Some(mem(494)), 6000).await.unwrap();
    m.tick_at(&rec, Some(core(70)), Some(mem(493)), 7000).await.unwrap();

    let a = rec.answered.lock().unwrap()[0].clone();
    assert_eq!(a["schema"], 1);
    assert_eq!(a["sequence"], 6);
    let held: Vec<u64> = points(&a).iter().map(|p| p["value"].as_f64().unwrap() as u64).collect();
    assert_eq!(held, [500, 499, 498, 497, 496, 495], "every reading, from before anyone watched");
    let seq = a["sequence"].as_u64().unwrap();
    let after: Vec<u64> = rec.emitted.lock().unwrap().iter()
        .filter(|(s, v)| s == MEMORY && v["sequence"].as_u64().unwrap() > seq)
        .map(|(_, v)| v["available_bytes"].as_u64().unwrap())
        .collect();
    assert_eq!(after, [494, 493], "the stream goes on from the history's last reading, nothing lost or twice");
}

#[tokio::test]
async fn cpu_and_pressure_name_their_series() {
    let rec = Rec::default();
    let mut m = Monitor::new(Config::from_args(["--history-cores".to_string()]));
    for i in 0..3u64 {
        m.tick_at(&rec, Some(core(i * 10)), Some(mem(500)), i * 1000).await.unwrap();
        let p = pressure_of(Some("0.50 0.40 0.30 1/100 1"), Some("some avg10=1.00 avg60=0 avg300=0 total=0\n"), None, None);
        m.tick_pressure_at(&rec, p, i * 1000).await.unwrap();
    }
    let cpu = m.history(br#"{"stream":"hw.cpu"}"#, 3000).unwrap();
    let names: Vec<&str> = cpu["series"].as_array().unwrap().iter().map(|s| s["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["aggregate_usage_percent", "cores.0.usage_percent", "cores.1.usage_percent"]);
    assert_eq!(cpu["sequence"], 2, "the first reading has nothing to compare");
    let pressure = m.history(br#"{"stream":"hw.pressure"}"#, 3000).unwrap();
    let series = pressure["series"].as_array().unwrap();
    assert_eq!(series.len(), 7);
    assert_eq!(series[0]["name"], "load.0");
    assert_eq!(series[0]["points"].as_array().unwrap().len(), 3);
    assert_eq!(series[1]["name"], "cpu.some_avg10");
    assert_eq!(series[3]["points"].as_array().unwrap().len(), 0, "a kernel with no memory pressure gives no point");
}

#[tokio::test]
async fn a_history_the_application_keeps_none_of_is_unsupported() {
    let rec = Rec::default();
    let mut m = Monitor::new(Config::from_args(["--history-seconds", "0"].map(String::from)));
    m.tick_at(&rec, Some(core(0)), Some(mem(500)), 0).await.unwrap();
    m.ask(&rec, &ask(r#"{"stream":"hw.memory"}"#)).await.unwrap();
    m.ask(&rec, &ask(r#"{"stream":"hw.disk"}"#)).await.unwrap();
    m.ask(&rec, &ask(r#"{"seconds":60}"#)).await.unwrap();
    let failed: Vec<String> = rec.failed.lock().unwrap().iter().map(|(c, _)| c.clone()).collect();
    assert_eq!(failed, ["unsupported", "not_found", "invalid"]);
}

#[test]
fn the_arguments_of_the_history() {
    let c = Config::default();
    assert_eq!((c.history_seconds, c.history_cores), (21_600, false), "on by default, six hours, no core");
    let c = Config::from_args(["--history-cores", "--history-seconds", "3600", "--interval-ms", "2000"].map(String::from));
    assert_eq!((c.history_seconds, c.history_cores, c.interval_ms), (3600, true, 2000));
}
