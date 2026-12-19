//! On-device line model: lines become templates (numbers abstracted into
//! slots), an order-2 Markov chain picks the next template, and the slots are
//! filled by extrapolating what those numbers did last time.

use std::{
    collections::{HashMap, VecDeque},
    sync::Arc,
    time::Instant,
};

use async_trait::async_trait;
use chrono::Local;
use dashmap::DashMap;
use once_cell::sync::Lazy;
use rand::RngExt;
use regex::Regex;
use uuid::Uuid;

use super::{NextLinePredictor, PredictionContext};
use crate::{
    domain::{Confidence, Prediction, PredictorKind},
    error::Result,
};

static NUMBER: Lazy<Regex> = Lazy::new(|| Regex::new(r"\d+").expect("static regex"));
const SLOT: char = '\u{1F}';

type TemplateId = u32;

fn decompose(line: &str) -> (String, Vec<String>) {
    let mut tpl = String::with_capacity(line.len());
    let mut slots = Vec::new();
    let mut last = 0;
    for m in NUMBER.find_iter(line) {
        tpl.push_str(&line[last..m.start()]);
        tpl.push(SLOT);
        slots.push(m.as_str().to_owned());
        last = m.end();
    }
    tpl.push_str(&line[last..]);
    (tpl, slots)
}

/// Text of `tpl` before its `i`-th slot.
fn prefix_before_slot(tpl: &str, i: usize) -> Option<&str> {
    tpl.match_indices(SLOT).nth(i).map(|(at, _)| &tpl[..at])
}

#[derive(Debug, Default, Clone)]
struct SlotHistory {
    prev: Option<Vec<String>>,
    last: Option<Vec<String>>,
    /// Observed (min, max) per slot.
    range: Vec<(u64, u64)>,
    /// The slot has gone down at least once: treat as round-robin (worker-1..3).
    cyclic: Vec<bool>,
}

impl SlotHistory {
    fn push(&mut self, slots: Vec<String>) {
        if self.range.len() < slots.len() {
            self.range.resize(slots.len(), (u64::MAX, 0));
            self.cyclic.resize(slots.len(), false);
        }
        for (i, v) in slots.iter().enumerate() {
            let Ok(v) = v.parse::<u64>() else { continue };
            let r = &mut self.range[i];
            *r = (r.0.min(v), r.1.max(v));
            if let Some(Ok(before)) = self.last.as_ref().and_then(|l| l.get(i)).map(|s| s.parse::<u64>()) {
                if v < before {
                    self.cyclic[i] = true;
                }
            }
        }
        self.prev = self.last.take();
        self.last = Some(slots);
    }
}

pub struct TemplateModel {
    interner: DashMap<Arc<str>, TemplateId>,
    templates: Vec<Arc<str>>,
    counts: Vec<u32>,
    order1: HashMap<TemplateId, HashMap<TemplateId, u32>>,
    order2: HashMap<(TemplateId, TemplateId), HashMap<TemplateId, u32>>,
    history: HashMap<TemplateId, SlotHistory>,
    recent: VecDeque<(TemplateId, Vec<String>)>,
    ring: VecDeque<String>,
    ring_cap: usize,
}

impl TemplateModel {
    pub fn new(context: usize) -> Self {
        Self {
            interner: DashMap::new(),
            templates: Vec::new(),
            counts: Vec::new(),
            order1: HashMap::new(),
            order2: HashMap::new(),
            history: HashMap::new(),
            recent: VecDeque::with_capacity(3),
            ring: VecDeque::with_capacity(context.max(1)),
            ring_cap: context.max(1),
        }
    }

    fn intern(&mut self, tpl: String) -> TemplateId {
        if let Some(id) = self.interner.get(tpl.as_str()) {
            return *id;
        }
        let id = self.templates.len() as TemplateId;
        let arc: Arc<str> = tpl.into();
        self.interner.insert(arc.clone(), id);
        self.templates.push(arc);
        self.counts.push(0);
        id
    }

    pub fn observe(&mut self, line: &str) {
        let line = line.trim_end_matches('\r');
        if self.ring.len() == self.ring_cap {
            self.ring.pop_front();
        }
        self.ring.push_back(line.to_owned());

        let (tpl, slots) = decompose(line);
        let id = self.intern(tpl);
        self.counts[id as usize] += 1;
        if let Some(&(b, _)) = self.recent.back() {
            *self.order1.entry(b).or_default().entry(id).or_default() += 1;
            if self.recent.len() >= 2 {
                let a = self.recent[self.recent.len() - 2].0;
                *self.order2.entry((a, b)).or_default().entry(id).or_default() += 1;
            }
        }
        self.history.entry(id).or_default().push(slots.clone());
        self.recent.push_back((id, slots));
        while self.recent.len() > 2 {
            self.recent.pop_front();
        }
    }

    pub fn recent_lines(&self, n: usize) -> Vec<String> {
        let skip = self.ring.len().saturating_sub(n);
        self.ring.iter().skip(skip).cloned().collect()
    }

    pub fn predict(&self, temperature: f32) -> Option<(String, f32)> {
        let (b, _) = self.recent.back()?;
        let a = (self.recent.len() >= 2).then(|| self.recent[self.recent.len() - 2].0);

        let (dist, backoff) = if let Some(d) = a.and_then(|a| self.order2.get(&(a, *b))) {
            (d, 1.0)
        } else if let Some(d) = self.order1.get(b) {
            (d, 0.85)
        } else {
            // Never seen what follows this line: guess the most common line.
            let (best, _) = self
                .counts
                .iter()
                .enumerate()
                .max_by_key(|&(i, c)| (*c, std::cmp::Reverse(i)))?;
            return Some((self.render(best as TemplateId, temperature), 0.15));
        };

        let total: u32 = dist.values().sum();
        let mut options: Vec<(TemplateId, u32)> = dist.iter().map(|(k, v)| (*k, *v)).collect();
        options.sort_by_key(|&(id, _)| id);

        let chosen = if temperature < 0.5 {
            options.iter().max_by_key(|&&(id, c)| (c, std::cmp::Reverse(id)))?.0
        } else {
            let weights: Vec<f64> = options
                .iter()
                .map(|&(_, c)| (c as f64).powf(1.0 / temperature as f64))
                .collect();
            let sum: f64 = weights.iter().sum();
            let mut r = rand::rng().random::<f64>() * sum;
            let mut pick = options[0].0;
            for (w, &(id, _)) in weights.iter().zip(&options) {
                if r < *w {
                    pick = id;
                    break;
                }
                r -= w;
            }
            pick
        };

        let count = dist.get(&chosen).copied().unwrap_or(0);
        let conf = count as f32 / total.max(1) as f32 * backoff;
        Some((self.render(chosen, temperature), conf))
    }

    fn render(&self, id: TemplateId, temperature: f32) -> String {
        let tpl = &self.templates[id as usize];
        let hist = self.history.get(&id);
        let latest = self.recent.back().map(|(lid, slots)| (&self.templates[*lid as usize], slots));
        let mut out = String::with_capacity(tpl.len() + 16);
        let mut i = 0;
        for ch in tpl.chars() {
            if ch == SLOT {
                out.push_str(&self.fill(tpl, i, hist, latest, temperature));
                i += 1;
            } else {
                out.push(ch);
            }
        }
        out
    }

    fn fill(
        &self,
        tpl: &str,
        i: usize,
        hist: Option<&SlotHistory>,
        latest: Option<(&Arc<str>, &Vec<String>)>,
        temperature: f32,
    ) -> String {
        let last = hist.and_then(|h| h.last.as_ref()).and_then(|s| s.get(i));
        let prev = hist.and_then(|h| h.prev.as_ref()).and_then(|s| s.get(i));
        let Some(last) = last else { return "0".into() };
        let Ok(l) = last.parse::<u64>() else { return last.clone() };

        let cyclic = hist.and_then(|h| h.cyclic.get(i)).copied().unwrap_or(false);
        let delta = match prev.and_then(|p| p.parse::<u64>().ok()) {
            Some(p) if p <= l => l - p,
            // Just wrapped around: assume the usual unit step.
            Some(_) if cyclic => 1,
            _ => 0,
        };
        let mut next = l.saturating_add(delta);
        if cyclic {
            if let Some(&(min, max)) = hist.and_then(|h| h.range.get(i)) {
                if next > max {
                    next = min;
                }
            }
        }

        // A column whose leading text matches the newest line is a "clock".
        // Leading timestamps (nothing but digits and punctuation before them)
        // are copied verbatim; counters never run backwards and never jump
        // ahead of the newest line by more than one step.
        let mut clock = false;
        if let Some((ltpl, lslots)) = latest {
            if let (Some(a), Some(b), Some(v)) =
                (prefix_before_slot(tpl, i), prefix_before_slot(ltpl, i), lslots.get(i))
            {
                if a == b {
                    if !a.chars().any(char::is_alphabetic) {
                        return v.clone();
                    }
                    if let (false, Ok(lo)) = (cyclic, v.parse::<u64>()) {
                        clock = true;
                        next = next.clamp(lo, lo.saturating_add(delta));
                    }
                }
            }
        }

        if temperature >= 0.5 && !clock {
            let spread = delta.saturating_mul(2).max(next / 20).max(1);
            next = next.saturating_add(rand::rng().random_range(0..=spread));
        }
        if last.len() > 1 && last.starts_with('0') {
            format!("{next:0width$}", width = last.len())
        } else {
            next.to_string()
        }
    }
}

/// Adapter exposing [`TemplateModel`] through the predictor trait.
pub struct TemplatePredictor {
    label: Arc<str>,
}

impl TemplatePredictor {
    pub fn new() -> Self {
        Self { label: "markov".into() }
    }
}

impl Default for TemplatePredictor {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl NextLinePredictor for TemplatePredictor {
    fn kind(&self) -> PredictorKind {
        PredictorKind::Template
    }

    fn label(&self) -> Arc<str> {
        self.label.clone()
    }

    async fn predict(&self, ctx: &PredictionContext) -> Result<Option<Prediction>> {
        let started = Instant::now();
        let guess = ctx.model.read().predict(ctx.temperature);
        Ok(guess.map(|(text, conf)| Prediction {
            id: Uuid::new_v4(),
            file: ctx.file,
            seq: ctx.seq,
            text,
            confidence: Confidence::new(conf),
            source: self.kind(),
            label: self.label(),
            latency: started.elapsed(),
            created_at: Local::now(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn learns_alternation_and_counts_up() {
        let mut m = TemplateModel::new(10);
        for i in 0..6 {
            m.observe(&format!("[12:00:0{i}] request id={} started", 100 + i));
            m.observe(&format!("[12:00:0{i}] request id={} done in 5ms", 100 + i));
        }
        let (next, conf) = m.predict(0.0).unwrap();
        assert_eq!(next, "[12:00:05] request id=106 started");
        assert!(conf > 0.9);
        m.observe("[12:00:06] request id=106 started");
        let (next, _) = m.predict(0.0).unwrap();
        assert_eq!(next, "[12:00:06] request id=106 done in 5ms");
    }

    #[test]
    fn keeps_zero_padding() {
        let mut m = TemplateModel::new(10);
        m.observe("frame 0007");
        m.observe("frame 0008");
        let (next, _) = m.predict(0.0).unwrap();
        assert_eq!(next, "frame 0009");
    }

    #[test]
    fn timestamps_are_copied_and_round_robin_wraps() {
        let mut m = TemplateModel::new(10);
        for n in 0..7u32 {
            m.observe(&format!("2026-12-19 05:55:5{n} INFO [worker-{}] GET /items/{}", n % 3 + 1, 1000 + n));
        }
        // last: 05:55:56, worker-1, item 1006
        let (next, _) = m.predict(0.0).unwrap();
        assert_eq!(next, "2026-12-19 05:55:56 INFO [worker-2] GET /items/1007");
        m.observe("2026-12-19 05:55:57 INFO [worker-2] GET /items/1007");
        m.observe("2026-12-19 05:55:58 INFO [worker-3] GET /items/1008");
        let (next, _) = m.predict(0.0).unwrap();
        assert_eq!(next, "2026-12-19 05:55:58 INFO [worker-1] GET /items/1009");
    }
}
