use super::*;
use crate::{
    chart::diagram::{Card, Diagram, Edge, qualify},
    route::{Outcome, Taken},
    run_facts::WaitingFor,
};

pub(super) fn part(diagram: &Diagram, path: &NodePath) -> Option<String> {
    diagram
        .resolve(path)
        .and_then(|(_, card)| card.part.as_deref())
        .or_else(|| diagram.part_for(path))
        .map(str::to_owned)
}

fn present(s: &str) -> Option<&str> {
    (!matches!(s.trim(), "" | "—")).then_some(s)
}

struct Identity<'a> {
    provider: &'a str,
    name: &'a str,
    configured: Option<&'a str>,
    machine: &'a str,
}
fn identity<'a>(view: &'a View, v: &Visit) -> Option<Identity<'a>> {
    if let Some(t) = v.record(view) {
        Some(Identity {
            provider: &t.provider,
            name: &t.agent_name,
            configured: t.configured_agent.as_deref(),
            machine: &t.machine,
        })
    } else {
        let row = view.steps.get(v.row)?;
        Some(Identity {
            provider: &row.agent.provider,
            name: &row.agent.agent_name,
            configured: None,
            machine: &row.git.machine,
        })
    }
}

impl Description {
    pub(super) fn add_evidence(&mut self, view: &View) {
        let mut agents: BTreeMap<&str, HashSet<(&str, &str)>> = BTreeMap::new();
        for v in &self.visits {
            if v.kind == "agent_task"
                && let Some(who) = identity(view, v)
            {
                agents
                    .entry(who.provider)
                    .or_default()
                    .insert((who.configured.unwrap_or_default(), who.name));
            }
        }
        let taken = &view.facts.route.taken;
        let outcomes: HashMap<_, _> = view
            .facts
            .route
            .outcomes
            .iter()
            .map(|o| (o.attempt.as_str(), o))
            .collect();
        let decisions: HashMap<_, _> = taken
            .iter()
            .filter_map(|e| Some((e.attempt.as_deref()?, e)))
            .collect();
        let mut first = HashMap::new();
        for (i, t) in view.facts.tries.iter().enumerate() {
            let mut path = t.path.clone();
            while path.pop().is_some() {
                first.entry(path.clone()).or_insert(i);
            }
        }
        let mut previous = HashMap::<usize, usize>::new();
        let mut intervals = Vec::new();
        let mut returns = HashSet::new();
        for (i, v) in self.visits.iter_mut().enumerate() {
            let record = v.record(view);
            let waiting = record
                .and_then(|t| t.intervals.last())
                .filter(|i| i.end.is_none())
                .and_then(|i| i.wait);
            if v.status == Status::Running && waiting.is_some() {
                v.status = Status::Paused;
            }
            if let Some(who) = identity(view, v) {
                v.actor = match v.kind.as_str() {
                    _ if v.status == Status::Skipped => None,
                    "approval_gate" => Some("You".to_owned()),
                    "shell_command" => present(who.machine).map(str::to_owned),
                    "agent_task" => {
                        match (
                            present(who.provider),
                            present(who.name).or_else(|| who.configured.and_then(present)),
                        ) {
                            (Some(provider), Some(name))
                                if agents.get(provider).is_some_and(|names| names.len() > 1)
                                    && provider != name =>
                            {
                                Some(format!("{provider} ({name})"))
                            }
                            (provider, name) => provider.or(name).map(str::to_owned),
                        }
                    }
                    "" => None,
                    _ => Some("Bruk".to_owned()),
                };
            }
            let Some(t) = record else { continue };
            if waiting == Some(WaitingFor::Questions) {
                v.status = Status::WaitingForAnswers;
            }
            v.consequence = consequence(
                view.chart.as_ref(),
                outcomes.get(t.id.as_str()).copied(),
                decisions.get(t.id.as_str()).copied(),
                |path| first.get(path).is_some_and(|at| Some(*at) < v.record),
            );
            if let Some(index) = v.record
                && let Some(prior) = previous.insert(v.step, index)
                && let Some(chart) = &view.chart
                && let Some((reason, attempt)) =
                    reason(chart, taken, &view.facts.tries[prior], t, |p| {
                        first.get(p).is_some_and(|&i| i <= prior)
                    })
            {
                v.returned_by = reason;
                returns.extend(attempt);
            }
            for (n, interval) in t.intervals.iter().enumerate() {
                if interval.wait.is_some() {
                    continue;
                }
                let start = interval.start;
                let end = match interval.end {
                    Some(end) if end.segment == start.segment => end.tick_ms,
                    None if t.outcome.is_none() && n + 1 == t.intervals.len() && !t.interrupted => {
                        u64::MAX
                    }
                    _ => continue,
                };
                if end > start.tick_ms {
                    intervals.push((start.segment, start.tick_ms, end, i));
                }
            }
        }
        for visit in &mut self.visits {
            if let VisitId::Attempt(id) = &visit.id {
                visit.consequence.sent_back = returns.contains(id.as_str());
            }
        }
        // The longest open interval witnesses every overlap in a segment.
        intervals.sort_unstable();
        let mut active: Option<(u64, u64, usize)> = None;
        for (segment, start, end, i) in intervals {
            if let Some((worker, until, j)) = active
                && segment == worker
                && start < until
            {
                if i != j {
                    self.visits[i].parallel = true;
                    self.visits[j].parallel = true;
                }
                if end <= until {
                    continue;
                }
            }
            active = Some((segment, end, i));
        }
    }
}

// A single unconditional hop can lead to a failure that was
// decided earlier. Reporting it successfully isn't a failed check.
fn is_decision(card: &Card, edge: &Edge) -> bool {
    edge.guard.is_some()
        || card.edges.iter().any(|other| {
            other.trigger == edge.trigger
                && other.invoke_id == edge.invoke_id
                && other.index != edge.index
        })
}

fn consequence(
    chart: Option<&Diagram>,
    outcome: Option<&Outcome>,
    taken: Option<&Taken>,
    earlier: impl Fn(&NodePath) -> bool,
) -> Consequence {
    let mut result = Consequence {
        choice: outcome.and_then(|o| o.choice.clone()),
        exit_code: outcome.and_then(|o| o.exit_code),
        ..Default::default()
    };
    if let (Some(chart), Some(taken)) = (chart, taken)
        && let Some((card, edge)) = chart.edge(&taken.frame, taken.edge)
    {
        result.route = edge.route_words().map(str::to_owned);
        let (_, scope) = chart.scope(&taken.frame);
        // An observed failure destination, or bypassing a verified
        // success check on a bounded retry. Never parse the author's prose.
        let returns = matches!(edge.targets.as_slice(), [target]
            if earlier(&qualify(&taken.frame, target)));
        result.adverse = edge.trigger == "onDone"
            && is_decision(card, edge)
            && (ends_in_failure(scope, edge)
                || result.exit_code.is_some_and(|code| {
                    code != 0 && check_failed(scope, card, edge, code, returns)
                }));
    }
    result
}

fn check_failed(scope: &Diagram, card: &Card, edge: &Edge, code: i64, returns: bool) -> bool {
    let Some(id) = edge.invoke_id.as_deref() else {
        return false;
    };
    if !card
        .invocations
        .iter()
        .any(|call| call.id == id && call.src == "bruk.shell")
    {
        return false;
    }
    let exits = |candidate: &Edge, taken| {
        if candidate.guard_type.as_deref() != Some("bruk.when") {
            return None;
        }
        crate::expressions::Expression::parse(candidate.guard.as_deref()?)
            .ok()?
            .recorded_exits(id, taken)
    };
    let mut pass = false;
    let mut retry = false;
    let mut choices = card
        .edges
        .iter()
        .filter(|e| e.invoke_id == edge.invoke_id && e.trigger == edge.trigger);
    while let Some(candidate) = choices.next() {
        retry |= candidate.counter.is_some();
        if candidate.index == edge.index {
            if !pass {
                return false;
            }
            if retry && (candidate.counter.is_some() || candidate.guard.is_none()) {
                return true;
            }
            // A bounded repair can use a context field instead of a
            // counter. Require a return to earlier work, an explicit
            // nonzero branch and a terminal fallback for this check.
            return returns
                && exits(edge, true)
                    .is_some_and(|codes| codes.contains(&code) && !codes.contains(&0))
                && choices
                    .next()
                    .is_some_and(|last| last.guard.is_none() && ends_in_failure(scope, last));
        }
        pass |= exits(candidate, false).as_deref() == Some(&[0]);
    }
    false
}

fn ends_in_failure(scope: &Diagram, edge: &Edge) -> bool {
    let mut current = edge;
    for _ in 0..scope.cards.len() {
        let [target] = current.targets.as_slice() else {
            return false;
        };
        let Some(card) = scope.cards.iter().find(|c| c.path == *target) else {
            return false;
        };
        if card.invocations.iter().any(|call| call.src == "bruk.fail") {
            return true;
        }
        let [next] = card.edges.as_slice() else {
            return false;
        };
        if next.guard.is_some() || !matches!(next.trigger.as_str(), "always" | "onDone") {
            return false;
        }
        current = next;
    }
    false
}

fn reason<'a>(
    chart: &Diagram,
    taken: &'a [Taken],
    prior: &TryRecord,
    t: &TryRecord,
    seen: impl Fn(&NodePath) -> bool,
) -> Option<(Option<String>, Option<&'a str>)> {
    let slice = taken.get(prior.route_start?..t.route_start?)?;
    let mut decision = None;
    let mut attempt = None;
    // Find the first recorded decision between these visits in the
    // same lane or an enclosing scope. Unconditional hops aren't causes.
    for event in slice {
        let Some((card, edge)) = chart.edge(&event.frame, event.edge) else {
            continue;
        };
        let source = qualify(&event.frame, &card.path);
        if t.lanes.iter().any(|lane| {
            let mut block = lane.clone();
            block.pop();
            source.is_within(&block) && source != *lane && !source.is_within(lane)
        }) {
            continue;
        }
        if event.attempt.as_deref() != Some(&prior.id)
            && source != prior.path
            && !prior.path.is_within(&source)
            && chart.scope(&event.frame).1.cards.iter().any(|c| {
                c.lane
                    && card.path.is_within(&c.path)
                    && !prior.path.is_within(&qualify(&event.frame, &c.path))
            })
        {
            continue;
        }
        if is_decision(card, edge) || edge.trigger == "onError" {
            attempt = event.attempt.as_deref();
            if let Some(words) = edge.route_words() {
                decision = Some(format!("{} — {words}", card.title));
            } else if let [target] = edge.targets.as_slice()
                && let Some(next) = chart
                    .scope(&event.frame)
                    .1
                    .cards
                    .iter()
                    .find(|c| c.path == *target)
            {
                decision = Some(format!("{} led to {}", card.title, next.title));
            }
        }
        if edge
            .targets
            .iter()
            .any(|target| seen(&qualify(&event.frame, target)))
        {
            return Some((decision, attempt.or(event.attempt.as_deref())));
        }
    }
    None
}
