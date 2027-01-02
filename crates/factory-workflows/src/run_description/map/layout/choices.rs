//! Optional stops have a labeled departure. When the branch rejoins,
//! carry a second arm back to the actual destination. An early exit
//! has its own end label instead.
use super::*;

impl Plan {
    pub fn reason(&self, c: &Connection) -> String {
        // Several guards can lead to the same step (for example,
        // missing test command or exhausted attempts). Preserve both.
        let mut parts: Vec<(&NodePath, Vec<&str>)> = Vec::new();
        for &i in &c.decisions {
            let d = &self.decisions[i];
            let Some(words) = d.words.as_deref() else {
                continue;
            };
            if let Some((_, alternatives)) = parts.iter_mut().find(|(path, _)| **path == d.from) {
                if !alternatives.contains(&words) {
                    alternatives.push(words);
                }
            } else {
                parts.push((&d.from, vec![words]));
            }
        }
        if parts.is_empty() {
            return "Depending on the result".into();
        }
        parts
            .into_iter()
            .map(|(_, a)| a.join(" or "))
            .collect::<Vec<_>>()
            .join(" · ")
    }
}
impl Layout {
    fn position(&self, id: usize) -> Option<Point> {
        self.stations
            .iter()
            .find(|s| s.id == id)
            .map(|s| s.circle.center())
    }
    fn branch(&mut self, m: Metrics, from: Point, to: Point, edge: usize, join: bool) {
        let (upper, lower) = if join { (to, from) } else { (from, to) };
        let x = if join { self.width - 21. } else { 21. };
        let y = upper.y + m.diameter() / 2. + 4.;
        let mut line = vec![
            upper,
            Point { x: upper.x, y },
            Point { x, y },
            Point { x, y: lower.y },
            lower,
        ];
        if join {
            line.reverse()
        }
        self.track(edge, true, line);
    }

    pub(super) fn side(
        &mut self,
        p: &Plan,
        m: Metrics,
        line: &[usize],
        remaining: &mut BTreeSet<usize>,
    ) {
        let first = line[0];
        let mut origins = Vec::new();
        for (k, c) in p
            .connections
            .iter()
            .enumerate()
            .filter(|(_, c)| c.to == Destination::Stop(first) && c.retry.is_none())
        {
            let name = c.from.map_or("Start", |id| p.stops[id].title.as_str());
            self.caption(
                m,
                format!("Choice at {name} · {}", p.reason(c)),
                c.from,
                Some(k),
            );
            if let Some(from) = c.from.and_then(|id| self.position(id)) {
                origins.push((from, k));
            }
        }
        let points = self.row(p, m, line, remaining);
        for (from, edge) in origins {
            self.branch(m, from, points[0].1, edge, false)
        }
        let &(last, point) = points.last().unwrap();
        for (k, c) in p.outgoing(last).filter(|(_, c)| c.retry.is_none()) {
            match &c.to {
                Destination::Stop(id) => {
                    if let Some(target) = self.position(*id) {
                        self.branch(m, point, target, k, true);
                        self.caption(
                            m,
                            format!("Rejoins at {}", p.stops[*id].title),
                            Some(*id),
                            Some(k),
                        );
                    } else {
                        self.caption(
                            m,
                            format!("Continues at {}", p.stops[*id].title),
                            Some(*id),
                            Some(k),
                        );
                    }
                }
                Destination::Finish(_) => {
                    self.caption(m, format!("End · {}", p.reason(c)), None, Some(k))
                }
                Destination::Failure(_) => self.caption(
                    m,
                    format!("Ends in failure · {}", p.reason(c)),
                    None,
                    Some(k),
                ),
                Destination::State(path) => self.caption(m, format!("To {path}"), None, Some(k)),
            }
        }
        self.height += 16.;
    }
}
