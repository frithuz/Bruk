//! Finite graph for reading a run. Entering a group and completing
//! it are separate vertices. A composite has one expansion per call
//! site, regardless of how many times the machine visits it.
use crate::{
    NodePath,
    chart::diagram::{Call, Card, Diagram, Edge, qualify},
};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

pub type Index = usize;

#[derive(Clone, Copy, Debug)]
pub struct Link<'a> {
    pub to: Index,
    /// None for structural links (entry, fork, join and return).
    pub via: Option<&'a Edge>,
}

#[derive(Clone, Debug)]
pub struct Node<'a> {
    pub frame: NodePath,
    pub path: NodePath,
    pub card: &'a Card,
    pub work: Option<&'a Call>,
    pub part: Option<&'a str>,
    pub lanes: Vec<NodePath>,
    pub links: Vec<Link<'a>>,
    pub success: bool,
    pub fork: bool,
    pub join: Option<&'a str>,
}

#[derive(Default)]
pub struct Graph<'a> {
    pub nodes: Vec<Node<'a>>,
    pub start: Index,
    /// Index of each state on entry, including states without work.
    pub states: BTreeMap<NodePath, Index>,
    /// Enabled only for the conservative fallback, never a claim about an
    /// unknown or recursively referenced definition.
    pub incomplete: bool,
}

impl<'a> Graph<'a> {
    pub fn new(root: &'a Diagram) -> Self {
        let mut result = Self::default();
        if let Some((start, finish)) =
            result.expand(root, root, NodePath::new(), None, &[], &mut Vec::new())
        {
            result.start = start;
            result.nodes[finish].success = true;
        } else {
            result.incomplete = true;
        }
        result
    }

    fn expand(
        &mut self,
        root: &'a Diagram,
        scope: &'a Diagram,
        frame: NodePath,
        part: Option<&'a str>,
        inherited: &[NodePath],
        stack: &mut Vec<&'a str>,
    ) -> Option<(Index, Index)> {
        let mut starts = BTreeMap::new();
        let mut ends = BTreeMap::new();
        let mut calls = BTreeMap::new();
        for card in &scope.cards {
            let path = qualify(&frame, &card.path);
            let mut lanes = inherited.to_vec();
            lanes.extend(
                scope
                    .cards
                    .iter()
                    .filter(|c| c.lane && (card.path == c.path || card.path.is_within(&c.path)))
                    .map(|c| qualify(&frame, &c.path)),
            );
            let node = Node {
                frame: frame.clone(),
                path: path.clone(),
                card,
                work: None,
                part: card.part.as_deref().or(part),
                lanes,
                links: vec![],
                success: false,
                fork: false,
                join: None,
            };
            let start = self.nodes.len();
            self.states.insert(path.clone(), start);
            starts.insert(&card.path, start);
            self.nodes.push(node.clone());
            if card.kind == "Group" || card.kind == "Parallel" || card.path.is_empty() {
                ends.insert(&card.path, self.nodes.len());
                let mut end = node.clone();
                if card.kind == "Parallel" {
                    self.nodes[start].fork = true;
                    end.join = Some(
                        card.edges
                            .iter()
                            .find_map(|e| e.join.as_deref())
                            .unwrap_or("all"),
                    );
                }
                self.nodes.push(end);
            }
            for call in &card.invocations {
                let relative = card.path.child(&call.id);
                let call_path = path.child(&call.id);
                if let Some(name) = scope.calls.get(&relative) {
                    if !stack.contains(&name.as_str())
                        && stack.len() < 64
                        && let Some(child) = root.definitions.get(name)
                    {
                        stack.push(name);
                        let inner = self.expand(
                            root,
                            child,
                            call_path.clone(),
                            node.part,
                            &node.lanes,
                            stack,
                        );
                        stack.pop();
                        if let Some((entry, exit)) = inner {
                            self.connect(start, entry, None);
                            let completion = self.nodes.len();
                            self.nodes.push(node.clone());
                            self.connect(exit, completion, None);
                            calls.insert(relative, completion);
                            continue;
                        }
                    }
                    self.incomplete = true;
                }
                let job = self.nodes.len();
                calls.insert(relative, job);
                self.connect(start, job, None);
                self.nodes.push(Node {
                    path: call_path,
                    work: Some(call),
                    ..node.clone()
                });
            }
        }
        for card in &scope.cards {
            let start = starts[&card.path];
            let mut parent = card.path.clone();
            if parent.pop().is_some() {
                if card.entry || card.lane {
                    self.connect(*starts.get(&parent)?, start, None);
                }
                if card.kind == "Final" {
                    self.connect(start, *ends.get(&parent)?, None);
                }
                if card.lane
                    && let Some(&end) = ends.get(&card.path)
                    && !card.edges.iter().any(|e| e.trigger == "onDone")
                {
                    self.connect(end, *ends.get(&parent)?, None);
                }
            }
            for e in &card.edges {
                let from = if let Some(id) = &e.invoke_id {
                    let key = card.path.child(id);
                    if scope.calls.contains_key(&key) && e.trigger == "onError" {
                        start
                    } else {
                        *calls.get(&key)?
                    }
                } else if e.trigger == "onDone" {
                    ends.get(&card.path).copied().unwrap_or(start)
                } else {
                    start
                };
                for target in &e.targets {
                    if let Some(&to) = starts.get(target) {
                        self.connect(from, to, Some(e));
                    } else {
                        self.incomplete = true;
                    }
                }
            }
        }
        let root = NodePath::new();
        Some((*starts.get(&root)?, *ends.get(&root)?))
    }
    fn connect(&mut self, from: Index, to: Index, via: Option<&'a Edge>) {
        self.nodes[from].links.push(Link { to, via });
    }

    /// A linear traversal in authored order. Removing only edges to
    /// ancestors makes a DAG even for irreducible cycles.
    pub fn returns(&self) -> BTreeSet<(Index, Index)> {
        let mut result = BTreeSet::new();
        let mut state = vec![0; self.nodes.len()];
        for root in 0..state.len() {
            if state[root] != 0 {
                continue;
            }
            let mut stack = vec![(root, 0)];
            state[root] = 1;
            while let Some((from, i)) = stack.last_mut() {
                let Some(link) = self.nodes[*from].links.get(*i) else {
                    state[*from] = 2;
                    stack.pop();
                    continue;
                };
                *i += 1;
                match state[link.to] {
                    0 => {
                        state[link.to] = 1;
                        stack.push((link.to, 0));
                    }
                    1 => {
                        result.insert((*from, link.to));
                    }
                    _ => {}
                }
            }
        }
        result
    }

    pub fn reachable(&self, roots: &[Index]) -> Vec<bool> {
        let mut seen = vec![false; self.nodes.len()];
        let mut stack = roots.to_vec();
        while let Some(i) = stack.pop() {
            if !std::mem::replace(&mut seen[i], true) {
                stack.extend(self.nodes[i].links.iter().map(|l| l.to));
            }
        }
        seen
    }

    /// Stable topological order once the returns have been set aside.
    pub fn order(&self, back: &BTreeSet<(Index, Index)>) -> Vec<Index> {
        let mut degree = vec![0_usize; self.nodes.len()];
        for (i, n) in self.nodes.iter().enumerate() {
            for l in &n.links {
                if !back.contains(&(i, l.to)) {
                    degree[l.to] += 1;
                }
            }
        }
        let mut ready: BTreeSet<_> = (0..degree.len()).filter(|&i| degree[i] == 0).collect();
        let mut result = Vec::new();
        while let Some(i) = ready.pop_first() {
            result.push(i);
            for l in &self.nodes[i].links {
                if !back.contains(&(i, l.to)) {
                    degree[l.to] -= 1;
                    if degree[l.to] == 0 {
                        ready.insert(l.to);
                    }
                }
            }
        }
        result
    }

    /// Work on this pass precedes work reached only by a return.
    /// Start every active lane at distance zero so that following
    /// one through a loop cannot place a later round before a peer.
    pub fn upcoming_order(&self, roots: &[Index], back: &BTreeSet<(Index, Index)>) -> Vec<Index> {
        let mut round = vec![usize::MAX; self.nodes.len()];
        let mut queue = VecDeque::new();
        for &i in roots {
            round[i] = 0;
            queue.push_back(i);
        }
        while let Some(i) = queue.pop_front() {
            for l in &self.nodes[i].links {
                let returning = back.contains(&(i, l.to));
                let next = round[i] + usize::from(returning);
                if next < round[l.to] {
                    round[l.to] = next;
                    if returning {
                        queue.push_back(l.to);
                    } else {
                        queue.push_front(l.to);
                    }
                }
            }
        }
        let mut order = self.order(back);
        order.retain(|&i| round[i] != usize::MAX);
        order.sort_by_key(|&i| round[i]);
        order
    }

    pub fn predecessors(&self) -> Vec<Vec<Index>> {
        let mut incoming = vec![vec![]; self.nodes.len()];
        for (from, node) in self.nodes.iter().enumerate() {
            for link in &node.links {
                incoming[link.to].push(from);
            }
        }
        incoming
    }

    /// Least fixed point. Cycles with no way out never acquire success.
    /// For an all-lanes fork every lane needs a path to the join.
    pub fn can_finish(&self, incoming: &[Vec<Index>], exclude: Option<Index>) -> Vec<bool> {
        let mut possible = vec![false; self.nodes.len()];
        let mut queue = VecDeque::new();
        for (i, n) in self.nodes.iter().enumerate() {
            if n.success && Some(i) != exclude {
                queue.push_back(i);
                possible[i] = true;
            }
        }
        while let Some(i) = queue.pop_front() {
            for &p in &incoming[i] {
                let n = &self.nodes[p];
                if possible[p] || Some(p) == exclude || n.work.is_some_and(|c| c.src == "bruk.fail")
                {
                    continue;
                }
                if n.fork
                    && n.card
                        .edges
                        .iter()
                        .filter_map(|e| e.join.as_deref())
                        .all(|policy| policy == "all")
                    && n.links.iter().all(|l| l.via.is_none())
                    && n.links.iter().any(|l| !possible[l.to])
                {
                    continue;
                }
                possible[p] = true;
                queue.push_back(p);
            }
        }
        possible
    }
    /// A step is required only when removing it leaves no successful
    /// route. This bounds work by vertices and edges, never path count.
    pub fn required(&self, roots: &[Index]) -> Vec<bool> {
        let incoming = self.predecessors();
        let possible = self.can_finish(&incoming, None);
        let mut required = vec![false; self.nodes.len()];
        if self.incomplete || roots.is_empty() || !roots.iter().any(|&i| possible[i]) {
            return required;
        }
        let all = roots.len() > 1
            && roots.iter().all(|&i| {
                let n = &self.nodes[i];
                !n.lanes.is_empty()
                    && n.lanes.iter().all(|p| {
                        let mut parent = p.clone();
                        parent.pop();
                        self.states.get(&parent).is_some_and(|&fork| {
                            self.nodes[fork]
                                .card
                                .edges
                                .iter()
                                .filter_map(|e| e.join.as_deref())
                                .all(|j| j == "all")
                        })
                    })
            });
        for (i, n) in self.nodes.iter().enumerate() {
            if n.work.is_none() || !possible[i] {
                continue;
            }
            let without = self.can_finish(&incoming, Some(i));
            required[i] = if all {
                roots.iter().any(|&r| possible[r] && !without[r])
            } else {
                roots.iter().all(|&r| !without[r])
            };
        }
        required
    }
}
