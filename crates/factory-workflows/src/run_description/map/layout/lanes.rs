//! Lay out a fork once, at its first declared lane. Reserve gutters
//! for the two rails. Inner groups use an inset coordinate space.
use super::*;

impl Plan {
    pub fn track_state(&self, source: TrackSource) -> Travel {
        let lane = |g: usize, i: usize| {
            let lane = &self.parallel[g].lanes[i];
            match lane.state {
                State::Future => Travel::Ahead,
                State::Unknown => Travel::Unknown,
                State::Skipped => Travel::Bypassed,
                _ => Travel::Taken,
            }
        };
        match source {
            TrackSource::Order => Travel::Taken,
            TrackSource::Edge(i) => self.progress.travel[i],
            TrackSource::Lane { group, lane: i } => lane(group, i),
            TrackSource::Join(g) if self.parallel[g].joined => Travel::Taken,
            TrackSource::Split(g) | TrackSource::Join(g) => {
                let branches = &self.parallel[g].lanes;
                if branches.iter().all(|l| l.state == State::Skipped) {
                    Travel::Bypassed
                } else if matches!(source, TrackSource::Split(_))
                    && (0..branches.len()).any(|i| lane(g, i) == Travel::Taken)
                {
                    Travel::Taken
                } else {
                    Travel::Ahead
                }
            }
        }
    }
}

struct Series<'a> {
    plan: &'a Plan,
    open: &'a BTreeSet<NodePath>,
    m: Metrics,
}
impl Layout {
    pub(super) fn parallel(
        &mut self,
        plan: &Plan,
        m: Metrics,
        ids: BTreeSet<usize>,
        open: &BTreeSet<NodePath>,
    ) {
        let series = Series { plan, open, m };
        series.draw(self, ids, 0);
        // Name returns to another row and draw their extent beside
        // the group. Keep the inner validator loop inside its own row.
        for (index, cycle) in plan.loops.iter().enumerate() {
            let Some(group) = plan
                .parallel
                .iter()
                .find(|g| g.jobs().any(|id| cycle.target < id && id < cycle.origin))
            else {
                continue;
            };
            if group
                .jobs()
                .any(|id| id == cycle.origin || id == cycle.target)
            {
                continue;
            }
            let point = |id| {
                self.stations
                    .iter()
                    .find(|s| s.id == id)
                    .map(|s| s.circle.center())
            };
            if let Some((start, end)) = point(cycle.origin).zip(point(cycle.target))
                && let Some(link) = plan.connections.iter().position(|c| c.retry == Some(index))
                && m.width >= 360.
                && start.y > end.y
            {
                let right = m.width - 8.;
                let y = end.y + m.diameter() * 0.5 + 3.;
                let bottom = start.y + m.diameter() * 0.5 + 3.;
                self.track(
                    link,
                    true,
                    vec![
                        start,
                        Point {
                            x: start.x,
                            y: bottom,
                        },
                        Point {
                            x: right,
                            y: bottom,
                        },
                        Point { x: right, y },
                        Point { x: end.x, y },
                        end,
                    ],
                );
            }
        }
    }
    fn rail(&mut self, source: TrackSource, points: Vec<Point>) {
        self.tracks.push(Track {
            source,
            points,
            arrow: false,
        });
    }
    fn insert(&mut self, mut layer: Layout, x: f32, y: f32) {
        let offset = |r: &mut Rect| {
            r.x += x;
            r.y += y;
        };
        for s in &mut layer.stations {
            offset(&mut s.circle);
            offset(&mut s.text);
        }
        for c in &mut layer.captions {
            offset(&mut c.bounds);
        }
        for g in &mut layer.groups {
            offset(&mut g.bounds);
        }
        for t in &mut layer.tracks {
            for p in &mut t.points {
                p.x += x;
                p.y += y;
            }
        }
        self.stations.extend(layer.stations);
        self.tracks.extend(layer.tracks);
        self.captions.extend(layer.captions);
        self.groups.extend(layer.groups);
        self.height = y + layer.height;
    }
}
impl Series<'_> {
    fn draw(&self, out: &mut Layout, mut ids: BTreeSet<usize>, depth: usize) {
        let Self { plan: p, m, .. } = *self;
        let columns = ((m.width - 72.) / m.column()).floor().clamp(1., 8.) as usize;
        let mut previous = None;
        while let Some(&first) = ids.first() {
            if let Some(lane) = p.stops[first].lanes.get(depth)
                && let Some(k) = p
                    .parallel
                    .iter()
                    .position(|g| g.lanes.iter().any(|l| &l.path == lane))
            {
                let jobs = p.parallel[k]
                    .jobs()
                    .filter(|i| ids.remove(i))
                    .collect::<BTreeSet<_>>();
                self.fork(out, k, &jobs, depth);
                previous = None;
                continue;
            }
            let mut row = vec![first];
            ids.remove(&first);
            // Keep work in a lane in order. Don't link unrelated choices.
            while row.len() < columns {
                let Some(&next) = ids.first() else { break };
                let prior = *row.last().unwrap();
                if p.stops[next].lanes.len() > depth
                    || p.link(prior, next).is_none()
                    || p.outgoing(prior)
                        .filter(|(_, c)| matches!(c.to, Destination::Stop(_)) && c.retry.is_none())
                        .count()
                        > 1
                {
                    break;
                }
                row.push(next);
                ids.remove(&next);
            }
            if let Some(id) = previous
                && let Some(edge) = p.link(id, first)
            {
                out.caption(
                    m,
                    if p.condition(&p.connections[edge]).is_some() {
                        format!("Choice · {}", p.reason(&p.connections[edge]))
                    } else {
                        format!("After {}", p.stops[id].title)
                    },
                    Some(id),
                    Some(edge),
                )
            }
            if columns == 1 {
                out.ordered(p, m, row.iter().copied());
            } else {
                out.row(p, m, &row, &mut ids);
            }
            previous = row.last().copied();
            out.height += 10.;
        }
    }
    fn fork(&self, out: &mut Layout, k: usize, jobs: &BTreeSet<usize>, depth: usize) {
        let Self { plan: p, m, .. } = *self;
        let group = &p.parallel[k];
        let open = group.lanes.len() <= 6 || self.open.contains(&group.path);
        // Include the actual guarded entry when the fork is optional.
        if let Some((i, c)) = p.connections.iter().enumerate().find(|(_, c)| {
            c.retry.is_none()
                && c.from.is_some_and(|s| !jobs.contains(&s))
                && matches!(c.to,Destination::Stop(id) if jobs.contains(&id))
        }) && let Some(from) = c.from
        {
            let name = &p.stops[from].title;
            let entry = if p.condition(c).is_some() {
                format!("Choice at {name} · {}", p.reason(c))
            } else {
                format!("After {name}")
            };
            out.caption(m, entry, Some(from), Some(i));
        }
        let margin = if m.width >= 260. { 32. } else { 8. };
        let bounds = Rect {
            x: margin,
            y: out.height + 4.,
            w: m.width - 2. * margin,
            h: (m.line * if group.lanes.len() > 6 { 3. } else { 2. }).max(44.),
        };
        out.height = bounds.bottom() + 10.;
        out.groups.push(GroupHeader {
            group: k,
            bounds,
            open,
        });
        if !open {
            return;
        }
        let inset = if m.width >= 260. { 32. } else { 0. };
        let inner = Metrics {
            width: m.width - 2. * inset,
            ..m
        };
        let x = 19.;
        let right = m.width - x;
        let start = out.height;
        let mut stop = start;
        for (i, lane) in group.lanes.iter().enumerate() {
            let members = lane
                .jobs
                .iter()
                .copied()
                .filter(|id| jobs.contains(id))
                .collect::<BTreeSet<_>>();
            let source = TrackSource::Lane { group: k, lane: i };
            let one = members
                .first()
                .copied()
                .filter(|&id| members.len() == 1 && p.stops[id].lanes.len() == depth + 1);
            let mut layer = Layout {
                width: inner.width,
                ..Layout::default()
            };
            let top = out.height;
            if let Some(id) = one
                && inner.width >= m.column() + m.diameter()
            {
                // Direct lane. One native stop with its full label and
                // enough room beneath the label for the return arm.
                let h = (m.line * 4.).max(m.diameter());
                let circle = Rect {
                    x: 10.,
                    y: 4. + (h - m.diameter()) / 2.,
                    w: m.diameter(),
                    h: m.diameter(),
                };
                let text = Rect {
                    x: circle.right() + 12.,
                    y: 4.,
                    w: inner.width - circle.right() - 18.,
                    h,
                };
                layer.stations.push(Station { id, circle, text });
                layer.height = h + 26.;
                let center = circle.center();
                let point = Point {
                    x: center.x + inset,
                    y: center.y + top,
                };
                stop = top + h + 16.;
                out.rail(
                    source,
                    vec![
                        Point { x, y: point.y },
                        point,
                        Point {
                            x: point.x,
                            y: stop,
                        },
                        Point { x: right, y: stop },
                    ],
                );
            } else {
                layer.caption(inner, lane.label(), None, None);
                let child = Series {
                    plan: p,
                    m: inner,
                    open: self.open,
                };
                child.draw(&mut layer, members, depth + 1);
                // Independent insets prevent nested joins from intersecting
                // an ancestor's labels or other lanes' return tracks.
                if inset > 0. {
                    if layer.groups.is_empty()
                        && inner.width >= inner.column() * 2. + 72.
                        && let Some((first, last)) =
                            layer.stations.first().zip(layer.stations.last())
                    {
                        let a = first.circle.center();
                        let b = last.circle.center();
                        out.rail(
                            source,
                            vec![
                                Point { x, y: a.y + top },
                                Point {
                                    x: inset + a.x,
                                    y: a.y + top,
                                },
                            ],
                        );
                        stop = b.y + top;
                        out.rail(
                            source,
                            vec![
                                Point {
                                    x: inset + b.x,
                                    y: stop,
                                },
                                Point { x: right, y: stop },
                            ],
                        );
                    } else {
                        let y = top + layer.height + 5.;
                        out.rail(source, vec![Point { x, y }, Point { x: right, y }]);
                        stop = y;
                        layer.height += 14.;
                    }
                }
            }
            out.insert(layer, inset, top);
        }
        if inset > 0. {
            out.rail(
                TrackSource::Split(k),
                vec![Point { x, y: start }, Point { x, y: stop }],
            );
            out.rail(
                TrackSource::Join(k),
                vec![Point { x: right, y: start }, Point { x: right, y: stop }],
            );
        }
        out.caption(m, group.rule().into(), None, None);
        out.height += 6.;
    }
}
