//! One diff and context policy for the checkout and reported tool edits.
use factory_workflows::changes::{Hunk, PatchPart};
use imara_diff::{Algorithm, Diff, InternedInput};

pub(crate) struct TextChanges(Diff);

impl TextChanges {
    pub fn between(old: &[u8], new: &[u8]) -> Self {
        let input = InternedInput::new(old, new);
        let mut diff = Diff::compute(Algorithm::Histogram, &input);
        diff.postprocess_lines(&input);
        Self(diff)
    }

    pub fn counts(&self) -> (usize, usize) {
        (
            self.0.count_additions() as usize,
            self.0.count_removals() as usize,
        )
    }

    /// The supplied text has already been scrubbed with newlines intact.
    /// Borrow each line for just the time it takes the receiver to write it.
    pub fn visit(&self, old: &str, new: &str, mut emit: impl FnMut(PatchPart<'_>)) {
        const CONTEXT: u32 = 3;
        let old: Vec<_> = old.split_inclusive('\n').collect();
        let new: Vec<_> = new.split_inclusive('\n').collect();
        let changes: Vec<_> = self.0.hunks().collect();
        let mut rest = changes.as_slice();
        let context = |a: u32, b: u32| {
            let left = old.get(a as usize);
            let right = new.get(b as usize);
            let text = if left == right {
                right.copied().unwrap_or("")
            } else {
                "[redacted]"
            };
            PatchPart::Row {
                old: Some(a + 1),
                new: Some(b + 1),
                text,
            }
        };
        while let Some(first) = rest.first() {
            let mut end = 1;
            while end < rest.len()
                && rest[end].before.start - rest[end - 1].before.end <= 2 * CONTEXT
            {
                end += 1;
            }
            let last = &rest[end - 1];
            let mut a = first.before.start.saturating_sub(CONTEXT);
            let mut b = first.after.start.saturating_sub(CONTEXT);
            let stop = (last.before.end + CONTEXT).min(old.len() as u32);
            emit(PatchPart::Header(Hunk {
                before: a..stop,
                after: b..(last.after.end + CONTEXT).min(new.len() as u32),
            }));
            for hunk in &rest[..end] {
                while a < hunk.before.start {
                    emit(context(a, b));
                    a += 1;
                    b += 1;
                }
                for i in hunk.before.clone() {
                    emit(PatchPart::Row {
                        old: Some(i + 1),
                        new: None,
                        text: old.get(i as usize).copied().unwrap_or("[redacted]"),
                    });
                }
                for i in hunk.after.clone() {
                    emit(PatchPart::Row {
                        old: None,
                        new: Some(i + 1),
                        text: new.get(i as usize).copied().unwrap_or("[redacted]"),
                    });
                }
                a = hunk.before.end;
                b = hunk.after.end;
            }
            while a < stop {
                emit(context(a, b));
                a += 1;
                b += 1;
            }
            rest = &rest[end..];
        }
    }
}
