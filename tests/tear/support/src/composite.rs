// SPDX-License-Identifier: MIT

use serde_json::{Value, json};
use tear_host::{Failure, Host, Hosts, Test, TestInfo, World};

const WEIGHT_SCALE: u64 = 1_000;

pub struct Choice<A> {
    action: A,
    weight: u32,
}

impl<A> Choice<A> {
    pub fn exact(action: A) -> Self {
        Self { action, weight: 1 }
    }

    #[must_use]
    pub fn weight(mut self, weight: u32) -> Self {
        self.weight = weight;
        self
    }
}

pub type App<P> = <<P as Part>::Host as Host>::App;
pub type Action<P> = <<P as Part>::Host as Host>::Action;

pub trait Part: Send + Sync + 'static {
    type Host: Host;
    const HOST: &'static str;
    const STEPS: u32;

    fn host(&self) -> Self::Host;
    fn choices(&self, app: &App<Self>) -> Vec<Choice<Action<Self>>>;
    fn check(&self, app: &App<Self>) -> Result<(), Failure>;
}

trait Member: Send + Sync {
    fn name(&self) -> &'static str;
    fn steps(&self) -> u32;
    fn register(&self, hosts: Hosts) -> Hosts;
    fn offer(&self, w: &World<'_, Vec<u32>>) -> Vec<tear_host::Choice<Value>>;
    fn verify(&self, w: &World<'_, Vec<u32>>) -> Result<(), Failure>;
}

impl<P: Part> Member for P {
    fn name(&self) -> &'static str {
        P::HOST
    }

    fn steps(&self) -> u32 {
        P::STEPS
    }

    fn register(&self, hosts: Hosts) -> Hosts {
        hosts.host(P::HOST, self.host())
    }

    fn offer(&self, w: &World<'_, Vec<u32>>) -> Vec<tear_host::Choice<Value>> {
        let choices = self.choices(w.app::<App<P>>(P::HOST));
        let total: u64 = choices.iter().map(|c| u64::from(c.weight)).sum();
        choices
            .into_iter()
            .map(|c| {
                let action = serde_json::to_value(c.action).expect("action serializes to JSON");
                tear_host::Choice::exact(encode(P::HOST, action)).weight(share(
                    c.weight,
                    total,
                    P::STEPS,
                ))
            })
            .collect()
    }

    fn verify(&self, w: &World<'_, Vec<u32>>) -> Result<(), Failure> {
        self.check(w.app::<App<P>>(P::HOST))
    }
}

// Each part's share of draws follows its step budget, however many choices it offers.
fn share(weight: u32, total: u64, steps: u32) -> u32 {
    let scaled = u64::from(weight) * u64::from(steps) * WEIGHT_SCALE / total.max(1);
    u32::try_from(scaled).unwrap_or(u32::MAX).max(1)
}

fn tag(action: &Value) -> &str {
    match action {
        Value::String(name) => name,
        Value::Object(map) if map.len() == 1 => map.keys().next().map_or("act", String::as_str),
        _ => "act",
    }
}

// Tear keys --weight overrides and failure names by `kind`.
fn encode(host: &str, action: Value) -> Value {
    let kind = format!("{host}/{}", tag(&action));
    json!({ "kind": kind, "host": host, "action": action })
}

pub struct Composite {
    id: &'static str,
    description: &'static str,
    parts: Vec<Box<dyn Member>>,
}

impl Composite {
    pub fn new(id: &'static str, description: &'static str) -> Self {
        Self {
            id,
            description,
            parts: Vec::new(),
        }
    }

    #[must_use]
    pub fn part(mut self, part: impl Part) -> Self {
        self.parts.push(Box::new(part));
        self
    }

    fn budget(&self) -> u32 {
        self.parts.iter().map(|p| p.steps()).sum()
    }

    fn has_budget(&self, part: &dyn Member, used: &[u32], index: usize) -> bool {
        used[index] < part.steps() || used.iter().sum::<u32>() >= self.budget()
    }
}

impl Test for Composite {
    type State = Vec<u32>;
    type Action = Value;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: self.id.to_owned(),
            description: Some(self.description.to_owned()),
            max_steps: Some(self.budget()),
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        self.parts
            .iter()
            .fold(Hosts::new(), |hosts, part| part.register(hosts))
    }

    fn state(&self) -> Vec<u32> {
        vec![0; self.parts.len()]
    }

    fn choices(&self, w: &World<'_, Vec<u32>>) -> Vec<tear_host::Choice<Value>> {
        self.parts
            .iter()
            .enumerate()
            .filter(|(i, part)| self.has_budget(part.as_ref(), w.state, *i))
            .flat_map(|(_, part)| part.offer(w))
            .collect()
    }

    fn act(&self, w: &mut World<'_, Vec<u32>>, mut action: Value) -> Result<(), Failure> {
        let host = action["host"].as_str().unwrap_or_default().to_owned();
        let Some(index) = self.parts.iter().position(|p| p.name() == host) else {
            return Err(Failure::assert("act", format!("unknown part {host:?}")));
        };
        w.state[index] += 1;
        w.send(&host, action["action"].take());
        Ok(())
    }

    fn check(&self, w: &World<'_, Vec<u32>>) -> Result<(), Failure> {
        self.parts.iter().try_for_each(|part| part.verify(w))
    }
}
