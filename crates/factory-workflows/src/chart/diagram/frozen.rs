//! A frozen graph shares one copy of each composite. Its call sites
//! carry the qualified path, so repeating a call never aliases a sibling.
use super::{Card, Diagram, Edge};
use crate::{
    NodePath,
    frozen::Frozen,
    projection::Projection,
    registry::{Operation, Registry},
};

pub fn qualify(parent: &NodePath, relative: &NodePath) -> NodePath {
    relative
        .ids()
        .iter()
        .fold(parent.clone(), |p, id| p.child(id))
}

impl Diagram {
    pub fn frozen(frozen: &Frozen, live: &Registry) -> Result<Self, String> {
        let registry = frozen.registry(live)?;
        let build = |definition: &crate::frozen::Definition| -> Result<Self, String> {
            let doc = definition.document()?;
            let mut diagram = Self::build(&doc, &Projection::build(&doc, &registry));
            for card in &mut diagram.cards {
                for call in &mut card.invocations {
                    let operation = frozen.bindings.get(&call.src);
                    call.step_kind = operation.map(|op| op.step_kind(&call.src).to_owned());
                    if let Some(Operation::Composite(id)) = operation {
                        diagram.calls.insert(card.path.child(&call.id), id.clone());
                    }
                }
            }
            Ok(diagram)
        };
        let mut root = build(&frozen.workflow)?;
        for (id, definition) in &frozen.composites {
            root.definitions.insert(id.clone(), build(definition)?);
        }
        Ok(root)
    }

    /// Walk the longest composite prefix. A pre-composite history has
    /// no call table and still resolves to its outermost card.
    pub fn scope(&self, path: &NodePath) -> (NodePath, &Self) {
        let mut current = self;
        let mut parent = NodePath::new();
        let mut local = NodePath::new();
        for id in path.ids() {
            local.push(id);
            if let Some(child) = current
                .calls
                .get(&local)
                .and_then(|name| self.definitions.get(name))
            {
                parent = qualify(&parent, &local);
                current = child;
                local = NodePath::new();
            }
        }
        (parent, current)
    }

    pub fn resolve(&self, path: &NodePath) -> Option<(NodePath, &Card)> {
        let mut owner = path.clone();
        owner.pop()?;
        let (frame, diagram) = self.scope(&owner);
        let mut local = NodePath::new();
        for id in &path.ids()[frame.ids().len()..] {
            local.push(id);
        }
        let card = diagram.cards.iter().find(|c| {
            c.invocations.iter().any(|call| {
                let invocation = c.path.child(&call.id);
                invocation == local || local.is_within(&invocation)
            })
        })?;
        Some((qualify(&frame, &card.path), card))
    }

    pub fn edge(&self, frame: &NodePath, index: usize) -> Option<(&Card, &Edge)> {
        let (parent, diagram) = self.scope(frame);
        if parent != *frame {
            return None;
        }
        diagram
            .cards
            .iter()
            .find_map(|card| Some((card, card.edges.iter().find(|e| e.index == Some(index))?)))
    }

    pub fn redact(&mut self, redact: &impl Fn(&str) -> String) {
        for change in &mut self.counters {
            change.field = redact(&change.field);
        }
        for card in &mut self.cards {
            card.title = redact(&card.title);
            for id in card
                .invocations
                .iter_mut()
                .flat_map(|c| [&mut c.revise, &mut c.agent, &mut c.step_kind])
                .flatten()
            {
                *id = redact(id);
            }
            for s in [
                &mut card.part,
                &mut card.story.doing,
                &mut card.story.done,
                &mut card.story.next,
                &mut card.description,
            ]
            .into_iter()
            .flatten()
            {
                *s = redact(s)
            }
            for edge in &mut card.edges {
                for s in [&mut edge.note, &mut edge.condition, &mut edge.guard]
                    .into_iter()
                    .flatten()
                {
                    *s = redact(s)
                }
            }
        }
        for child in self.definitions.values_mut() {
            child.redact(redact);
        }
    }
}
