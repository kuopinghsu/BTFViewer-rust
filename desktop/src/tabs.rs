//! Trace tabs (TODO §12, V1 `_TraceTab`): one tab per opened trace, each
//! with its own view, cursors, marks, find and analysis state. The active
//! tab's state lives in the caller's shared cell; the others are stashed
//! here and swapped in on switch.

pub struct Tabs<T> {
    /// Tab title and, for every tab but the active one, its stashed state.
    entries: Vec<(String, Option<T>)>,
    active: usize,
}

impl<T> Default for Tabs<T> {
    fn default() -> Self {
        Tabs {
            entries: Vec::new(),
            active: 0,
        }
    }
}

impl<T> Tabs<T> {
    pub fn names(&self) -> Vec<String> {
        self.entries.iter().map(|(n, _)| n.clone()).collect()
    }

    pub fn active(&self) -> usize {
        self.active
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Tab `i`'s stashed state; `None` for the active tab (its state is the
    /// caller's) or an invalid index.
    pub fn stashed(&self, i: usize) -> Option<&T> {
        self.entries.get(i)?.1.as_ref()
    }

    /// Every stashed (inactive) tab's state.
    pub fn stashed_mut(&mut self) -> impl Iterator<Item = &mut T> {
        self.entries.iter_mut().filter_map(|(_, s)| s.as_mut())
    }

    /// Adds tab `name` and makes it active: `current` (the previously
    /// active tab, if any) is stashed and replaced by `fresh`.
    pub fn push(&mut self, name: String, current: &mut T, fresh: T) {
        if !self.entries.is_empty() {
            self.entries[self.active].1 = Some(std::mem::replace(current, fresh));
        }
        self.entries.push((name, None));
        self.active = self.entries.len() - 1;
    }

    /// Makes tab `i` active. False when `i` is already active or invalid.
    pub fn switch(&mut self, i: usize, current: &mut T) -> bool {
        if i == self.active || i >= self.entries.len() {
            return false;
        }
        let Some(next) = self.entries[i].1.take() else {
            return false;
        };
        self.entries[self.active].1 = Some(std::mem::replace(current, next));
        self.active = i;
        true
    }

    /// Next (or previous) tab, wrapping. False with fewer than two tabs.
    pub fn cycle(&mut self, forward: bool, current: &mut T) -> bool {
        let n = self.entries.len();
        if n < 2 {
            return false;
        }
        let i = if forward {
            (self.active + 1) % n
        } else {
            (self.active + n - 1) % n
        };
        self.switch(i, current)
    }

    /// Closes tab `i`. Closing the active tab activates its right neighbour
    /// (or the new last tab); closing the only tab leaves `fresh()`.
    pub fn close(&mut self, i: usize, current: &mut T, fresh: impl FnOnce() -> T) -> bool {
        if i >= self.entries.len() {
            return false;
        }
        if i != self.active {
            self.entries.remove(i);
            if i < self.active {
                self.active -= 1;
            }
            return true;
        }
        self.entries.remove(i);
        if self.entries.is_empty() {
            *current = fresh();
            self.active = 0;
            return true;
        }
        let next = i.min(self.entries.len() - 1);
        *current = self.entries[next]
            .1
            .take()
            .expect("inactive tabs are stashed");
        self.active = next;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tabs_stash_switch_cycle_and_close_like_v1() {
        let mut tabs = Tabs::default();
        let mut cur = "empty".to_string();
        tabs.push("a".into(), &mut cur, "x".into());
        assert_eq!(cur, "empty", "the first tab keeps the current state");
        cur = "A".into();
        tabs.push("b".into(), &mut cur, "B".into());
        tabs.push("c".into(), &mut cur, "C".into());
        assert_eq!(
            (tabs.names(), tabs.active(), cur.as_str()),
            (vec!["a".into(), "b".into(), "c".into()], 2, "C")
        );

        assert!(tabs.switch(0, &mut cur));
        assert_eq!(cur, "A");
        assert_eq!(tabs.stashed(0), None, "the active tab is the caller's");
        assert_eq!(tabs.stashed(2).map(String::as_str), Some("C"));
        assert!(!tabs.switch(0, &mut cur), "already active");
        assert!(!tabs.switch(9, &mut cur));
        assert!(tabs.cycle(false, &mut cur), "wraps to the last tab");
        assert_eq!((tabs.active(), cur.as_str()), (2, "C"));
        assert!(tabs.cycle(true, &mut cur));
        assert_eq!(cur, "A");

        // Closing an inactive tab before the active one shifts the index.
        tabs.switch(2, &mut cur);
        assert!(tabs.close(0, &mut cur, String::new));
        assert_eq!(
            (tabs.names(), tabs.active(), cur.as_str()),
            (vec!["b".into(), "c".into()], 1, "C")
        );
        // Closing the active last tab activates the new last one.
        assert!(tabs.close(1, &mut cur, String::new));
        assert_eq!((tabs.active(), cur.as_str()), (0, "B"));
        assert!(!tabs.cycle(true, &mut cur), "one tab");
        assert!(tabs.close(0, &mut cur, || "fresh".into()));
        assert_eq!((tabs.len(), cur.as_str()), (0, "fresh"));
    }
}
