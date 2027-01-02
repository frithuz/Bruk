use super::*;
use crate::{
    chart::diagram::{CounterEvent, qualify},
    route::Route,
};
use std::collections::VecDeque;

type Returns = BTreeSet<(Index, Index)>;

impl Plan {
    pub(super) fn read(diagram: &Diagram, run: &View, d: &Description) -> Self {
        let graph = Graph::new(diagram);
        let mut plan = Self::default();
        let n = graph.nodes.len();
        if n == 0 {
            return Self {
                simple: Some(Simple::Incomplete),
                ..Self::default()
            };
        }
        let edges = graph
            .nodes
            .iter()
            .map(|node| node.links.len())
            .sum::<usize>();
        // Dense machines use their authored order and original transitions
        // directly. Don't run a search for each edge of a complete graph.
        plan.simple = if graph.incomplete {
            Some(Simple::Incomplete)
        } else if edges > n.saturating_mul(6) || n > 2048 {
            Some(Simple::Dense)
        } else if graph.nodes.iter().any(|node| {
            node.links
                .iter()
                .any(|l| l.via.is_some_and(|e| e.targets.len() > 1))
        }) {
            Some(Simple::MultiTarget)
        } else {
            None
        };
        let back = graph.returns();
        let order = graph.order(&back);
        let required = if plan.simple.is_none() {
            graph.required(&[graph.start])
        } else {
            vec![false; n]
        };
        let mut ids = vec![None; n];
        let mut owners = BTreeMap::new();
        for &i in &order {
            let node = &graph.nodes[i];
            if node.work.is_none_or(|w| w.src == "bruk.fail") {
                continue;
            }
            let key = StepKey::Path(node.path.clone());
            let visits = d.step(&key).map(|s| s.visits.clone()).unwrap_or_default();
            if node.work.is_some_and(|w| w.src.starts_with("composite/")) {
                owners.insert(node.path.clone(), plan.stops.len());
            }
            ids[i] = Some(plan.stops.len());
            plan.stops.push(Stop {
                key,
                title: node.card.title.clone(),
                part: node.part.map(str::to_owned),
                required: required[i],
                lanes: node.lanes.clone(),
                visits,
            });
        }

        if !owners.is_empty() {
            // A frozen child wins over its enclosing call. Without
            // definitions, only the nearest known composite owns it.
            let exact = plan
                .stops
                .iter()
                .map(|s| s.key.clone())
                .collect::<BTreeSet<_>>();
            for step in d.steps.iter().filter(|s| !exact.contains(&s.key)) {
                let StepKey::Path(mut path) = step.key.clone() else {
                    continue;
                };
                while path.pop().is_some() {
                    if let Some(&id) = owners.get(&path) {
                        plan.stops[id].visits.extend(&step.visits);
                        plan.simple = Some(Simple::Incomplete);
                        break;
                    }
                }
            }
            for &id in owners.values() {
                plan.stops[id].visits.sort_unstable();
            }
        }

        let route = &run.facts.route;
        let decisions = plan.index_decisions(&graph, diagram, route);
        plan.connect(&graph, &ids, &back, &decisions, route);
        if plan.simple.is_none() {
            plan.spine(&graph, &order, &back, &ids);
        }
        if plan.simple.is_some() {
            plan.main = (0..plan.stops.len()).collect();
        } else {
            plan.find_detours();
        }
        plan.progress = plan.progress(run, d);
        plan.parallel = plan.groups(&graph, run, d);
        plan
    }

    fn index_decisions(
        &mut self,
        g: &Graph<'_>,
        diagram: &Diagram,
        route: &Route,
    ) -> Vec<Vec<Option<usize>>> {
        let mut by_edge = BTreeMap::new();
        for (i, t) in route.taken.iter().enumerate() {
            by_edge
                .entry((&t.frame, t.edge))
                .or_insert_with(Vec::new)
                .push(i);
        }
        g.nodes
            .iter()
            .map(|node| {
                node.links
                    .iter()
                    .map(|link| {
                        let e = link.via?;
                        let (_, scope) = diagram.scope(&node.frame);
                        let target = &g.nodes[link.to].path;
                        let mut effects = vec![];
                        for change in &scope.counters {
                            let applies = match change.on {
                                CounterEvent::Transition(i) => e.index == Some(i),
                                CounterEvent::Exit => change.state == node.card.path,
                                CounterEvent::Entry => {
                                    qualify(&node.frame, &change.state) == *target
                                }
                            };
                            if applies {
                                let op = if change.reset { "Reset" } else { "Increment" };
                                effects.push(format!("{op} {}", change.field));
                            }
                        }
                        let id = self.decisions.len();
                        self.decisions.push(Decision {
                            frame: node.frame.clone(),
                            edge: e.index,
                            from: qualify(&node.frame, &node.card.path),
                            trigger: e.trigger.clone(),
                            invoke: e.invoke_id.clone(),
                            words: e.route_words().map(str::to_owned),
                            guard: e.guard.clone(),
                            counter: e.counter.clone(),
                            effects,
                            occurrences: e
                                .index
                                .and_then(|i| by_edge.get(&(&node.frame, i)))
                                .cloned()
                                .unwrap_or_default(),
                        });
                        Some(id)
                    })
                    .collect()
            })
            .collect()
    }

    /// Follow machine-only states once per source, stopping at the next
    /// work. A convergence shares its suffix. Keep all of its incoming
    /// decisions without multiplying the paths into that suffix.
    fn connect(
        &mut self,
        g: &Graph<'_>,
        ids: &[Option<usize>],
        back: &Returns,
        details: &[Vec<Option<usize>>],
        route: &Route,
    ) {
        let mut returns = BTreeMap::new();
        let components = regions(g);
        let n = g.nodes.len();
        for source in std::iter::once(g.start).chain((0..n).filter(|&i| ids[i].is_some())) {
            let mut queue = VecDeque::from([source]);
            let mut seen = vec![false; n];
            let mut via = vec![Vec::new(); n];
            let mut ends = Vec::new();
            seen[source] = true;
            while let Some(i) = queue.pop_front() {
                for (slot, link) in g.nodes[i].links.iter().enumerate() {
                    let to = link.to;
                    let node = &g.nodes[to];
                    let edge = (i, to);
                    let is_return = components[i] == components[to] && back.contains(&edge);
                    let destination = if let Some(id) = ids[to] {
                        Some(Destination::Stop(id))
                    } else if node.card.kind == "Final"
                        && node.frame.is_empty()
                        && node.path.ids().len() == 1
                    {
                        Some(Destination::Finish(node.path.clone()))
                    } else if node.links.is_empty() {
                        Some(if node.work.is_some_and(|w| w.src == "bruk.fail") {
                            Destination::Failure(node.path.clone())
                        } else if node.success {
                            Destination::Finish(node.path.clone())
                        } else {
                            Destination::State(node.path.clone())
                        })
                    } else {
                        None
                    };
                    let hop = (i, details[i][slot], is_return.then_some(edge));
                    if let Some(end) = destination {
                        ends.push((end, hop));
                    } else {
                        via[to].push(hop);
                        if !std::mem::replace(&mut seen[to], true) {
                            queue.push_back(to);
                        }
                    }
                }
            }
            // Reverse the shared suffix to collect only decisions which
            // could reach this exit. Each vertex is visited at most once.
            let mut stamp = vec![0; n];
            let mut stack = Vec::new();
            for (k, (to, last)) in ends.into_iter().enumerate() {
                let mut decisions = vec![];
                let mut retry = None;
                stack.push(last);
                while let Some((prev, decision, edge)) = stack.pop() {
                    if let Some(id) = decision {
                        decisions.push(id);
                    }
                    if let Some(edge) = edge {
                        retry = Some(edge);
                    }
                    if prev != source && std::mem::replace(&mut stamp[prev], k + 1) != k + 1 {
                        stack.extend(via[prev].iter().copied())
                    }
                }
                decisions.reverse();
                let retry = retry.and_then(|(a, b)| {
                    let origin = ids[source]?;
                    let Destination::Stop(target) = to else {
                        return None;
                    };
                    if self.simple == Some(Simple::Dense) {
                        return None;
                    }
                    Some(*returns.entry((a, b, origin, target)).or_insert_with(|| {
                        let info = super::super::upcoming::repeat(g, route, back, a, b);
                        self.loops.push(Loop {
                            origin,
                            target,
                            info,
                            via: vec![],
                        });
                        self.loops.len() - 1
                    }))
                });
                self.connections.push(Connection {
                    from: ids[source],
                    to,
                    decisions,
                    retry,
                });
            }
        }
    }

    /// Prefer the furthest successful exit by *shortest* distance.
    /// Consequently a shortcut past optional work always wins at a
    /// rejoin. A distinct earlier end doesn't shorten the main line.
    fn spine(&mut self, g: &Graph<'_>, order: &[usize], back: &Returns, ids: &[Option<StopId>]) {
        let n = g.nodes.len();
        let mut dist = vec![usize::MAX; n];
        let mut parent = vec![None; n];
        let mut tied = vec![false; n];
        let mut last_job = vec![None; n];
        let mut ends = vec![];
        dist[g.start] = 0;
        for &i in order {
            let node = &g.nodes[i];
            if dist[i] == usize::MAX || node.work.is_some_and(|w| w.src == "bruk.fail") {
                continue;
            }
            if node.card.kind == "Final" && node.frame.is_empty() && node.path.ids().len() == 1 {
                ends.push(i);
            }
            let next = dist[i] + usize::from(ids[i].is_some());
            for l in &node.links {
                let j = l.to;
                if back.contains(&(i, j)) {
                    continue;
                }
                if next < dist[j] {
                    dist[j] = next;
                    parent[j] = Some(i);
                    last_job[j] = ids[i].or(last_job[i]);
                    tied[j] = false;
                } else if next == dist[j]
                    && last_job[j] != ids[i].or(last_job[i])
                    && g.nodes[j].join.is_none()
                {
                    tied[j] = true;
                }
            }
        }
        ends.sort_by_key(|&i| std::cmp::Reverse(dist[i]));
        let Some(&exit) = ends.first() else {
            self.simple = Some(Simple::NoFinish);
            return;
        };
        if ends.get(1).is_some_and(|&other| dist[other] == dist[exit]) {
            self.simple = Some(Simple::Ambiguous);
            return;
        }
        let mut at = Some(exit);
        while let Some(i) = at {
            if tied[i] {
                self.simple = Some(Simple::Ambiguous);
                return;
            }
            if let Some(id) = ids[i] {
                self.main.push(id)
            }
            at = parent[i];
        }
        self.main.reverse();
        // Concurrent branches are all necessary under an all-lanes
        // join even though a single predecessor led to the join.
        let mut main = vec![false; self.stops.len()];
        for &id in &self.main {
            main[id] = true
        }
        self.main = (0..main.len())
            .filter(|&i| main[i] || self.stops[i].required)
            .collect();
    }

    fn find_detours(&mut self) {
        let mut incoming = vec![BTreeSet::new(); self.stops.len()];
        let mut exits = vec![false; self.stops.len()];
        for c in &self.connections {
            if let Some(from) = c.from {
                match c.to {
                    Destination::Stop(to) if c.retry.is_none() => {
                        incoming[to].insert(from);
                    }
                    Destination::Finish(_) => exits[from] = true,
                    _ => {}
                }
            }
        }
        // Keep only unambiguous detours on an arc. A stop reached
        // through another branch has its own lane and a labeled return.
        let mut used = BTreeSet::new();
        for cycle in &mut self.loops {
            let mut id = cycle.origin;
            let mut via = vec![];
            while !self.main.contains(&id)
                && !exits[id]
                && incoming[id].len() == 1
                && !used.contains(&id)
            {
                via.push(id);
                id = *incoming[id].first().unwrap();
            }
            if self.main.contains(&id) && self.main.contains(&cycle.target) {
                via.reverse();
                used.extend(via.iter().copied());
                cycle.origin = id;
                cycle.via = via;
            }
        }
    }
}

/// Kosaraju's two iterative traversals bound the work and stack for
/// cyclic regions, including an entire graph of mutually reachable jobs.
fn regions(g: &Graph<'_>) -> Vec<usize> {
    let n = g.nodes.len();
    let mut seen = vec![false; n];
    let mut order = Vec::with_capacity(n);
    for i in 0..n {
        if std::mem::replace(&mut seen[i], true) {
            continue;
        }
        let mut stack = vec![(i, 0)];
        while let Some((u, k)) = stack.last_mut() {
            if let Some(link) = g.nodes[*u].links.get(*k) {
                *k += 1;
                if !std::mem::replace(&mut seen[link.to], true) {
                    stack.push((link.to, 0));
                }
            } else {
                order.push(*u);
                stack.pop();
            }
        }
    }
    let mut region = vec![usize::MAX; n];
    let incoming = g.predecessors();
    for i in order.into_iter().rev() {
        if region[i] != usize::MAX {
            continue;
        }
        let mut stack = vec![i];
        region[i] = i;
        while let Some(u) = stack.pop() {
            for &v in &incoming[u] {
                if region[v] == usize::MAX {
                    region[v] = i;
                    stack.push(v);
                }
            }
        }
    }
    region
}
