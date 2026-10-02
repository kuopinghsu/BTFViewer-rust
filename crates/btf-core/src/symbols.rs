//! Typed task/core IDs (TODO §5.1). A [`Segment`](crate::parser::segments::Segment)
//! names its task and core by a small integer into the trace's
//! [`SymbolTable`] instead of a shared string, so the hot segment arrays are
//! plain `Copy` data. IDs are assigned in first-seen order while segments
//! are reconstructed, so the same file always gets the same IDs.

use std::collections::HashMap;

use crate::parser::Sym;

/// A raw task entity name, as an index into [`SymbolTable`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct TaskId(pub u32);

/// A core name, as an index into [`SymbolTable`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct CoreId(pub u32);

/// The task and core names of one trace, each stored once.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SymbolTable {
    tasks: Vec<Sym>,
    cores: Vec<Sym>,
    task_index: HashMap<Sym, u32>,
    core_index: HashMap<Sym, u32>,
}

fn intern(names: &mut Vec<Sym>, index: &mut HashMap<Sym, u32>, name: &str) -> u32 {
    if let Some(&i) = index.get(name) {
        return i;
    }
    let i = u32::try_from(names.len()).expect("fewer than 2^32 distinct names");
    let sym = Sym::from(name);
    names.push(sym.clone());
    index.insert(sym, i);
    i
}

impl SymbolTable {
    /// The ID of task `name`, assigning the next one on first sight.
    pub fn intern_task(&mut self, name: &str) -> TaskId {
        TaskId(intern(&mut self.tasks, &mut self.task_index, name))
    }

    /// The ID of core `name`, assigning the next one on first sight.
    pub fn intern_core(&mut self, name: &str) -> CoreId {
        CoreId(intern(&mut self.cores, &mut self.core_index, name))
    }

    /// The raw task name of `id`.
    pub fn task(&self, id: TaskId) -> &Sym {
        &self.tasks[id.0 as usize]
    }

    /// The core name of `id`.
    pub fn core(&self, id: CoreId) -> &Sym {
        &self.cores[id.0 as usize]
    }

    pub fn task_id(&self, name: &str) -> Option<TaskId> {
        self.task_index.get(name).copied().map(TaskId)
    }

    pub fn core_id(&self, name: &str) -> Option<CoreId> {
        self.core_index.get(name).copied().map(CoreId)
    }

    /// Every task name, in ID order.
    pub fn tasks(&self) -> &[Sym] {
        &self.tasks
    }

    /// Every core name, in ID order.
    pub fn cores(&self) -> &[Sym] {
        &self.cores
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_follow_first_sight_and_names_are_stored_once() {
        let mut t = SymbolTable::default();
        assert_eq!(t.intern_task("B"), TaskId(0));
        assert_eq!(t.intern_task("A"), TaskId(1));
        assert_eq!(t.intern_task("B"), TaskId(0));
        assert_eq!(t.intern_core("Core_1"), CoreId(0));
        assert_eq!(t.intern_core("Core_0"), CoreId(1));
        assert_eq!(&**t.task(TaskId(1)), "A");
        assert_eq!(&**t.core(CoreId(0)), "Core_1");
        assert_eq!(t.task_id("A"), Some(TaskId(1)));
        assert_eq!(t.core_id("Core_9"), None);
        assert_eq!(t.tasks().len(), 2);
        let (key, _) = t.task_index.get_key_value("B").unwrap();
        assert!(
            Sym::ptr_eq(t.task(TaskId(0)), key),
            "one allocation per name"
        );
    }
}
