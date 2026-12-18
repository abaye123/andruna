//! The child table: the processes this process started, from their start
//! until a wait collects them (ADR 0225).

use std::sync::Arc;

use super::status::End;

/// A child's state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Running,
    /// Ended and not waited for yet (a zombie).
    Ended(End),
}

/// One child process.
#[derive(Debug)]
pub struct Child {
    pub pid: i32,
    pub pgid: i32,
    pub sid: i32,
    /// The program's Linux path (`/proc/<pid>/exe`).
    pub exe: Vec<u8>,
    /// Its arguments (`/proc/<pid>/cmdline`).
    pub argv: Vec<Vec<u8>>,
    pub state: State,
    /// User and kernel CPU time in 100 ns units, once it ended.
    pub times: (u64, u64),
    /// The Windows process; `None` for a `vfork` child that ended before
    /// it executed a program, which never had one.
    pub(crate) process: Option<Arc<crate::sys::child::Process>>,
}

impl Child {
    /// A child without a Windows process (tests, and `vfork` children
    /// that `_exit` before `execve`).
    pub fn without_process(pid: i32, pgid: i32, sid: i32, state: State) -> Self {
        Self {
            pid,
            pgid,
            sid,
            exe: Vec::new(),
            argv: Vec::new(),
            state,
            times: (0, 0),
            process: None,
        }
    }
}

/// Which children a wait or a signal selects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Selector {
    /// Every child (`-1`, `P_ALL`).
    Any,
    /// One child.
    Pid(i32),
    /// The children in a process group.
    Group(i32),
}

/// What a wait finds.
#[derive(Debug, PartialEq, Eq)]
pub enum Found {
    /// An ended child (removed from the table when reaped), with its CPU
    /// times.
    Ended {
        pid: i32,
        end: End,
        times: (u64, u64),
    },
    /// Selected children exist, none has ended.
    Running,
    /// No child is selected (`ECHILD`).
    None,
}

/// The children of a process.
#[derive(Debug, Default)]
pub struct Table {
    children: Vec<Child>,
}

impl Table {
    pub const fn new() -> Self {
        Self {
            children: Vec::new(),
        }
    }

    pub fn add(&mut self, c: Child) {
        self.children.retain(|x| x.pid != c.pid);
        self.children.push(c);
    }

    pub fn get(&self, pid: i32) -> Option<&Child> {
        self.children.iter().find(|c| c.pid == pid)
    }

    /// The children's pids, in the order they started.
    pub fn pids(&self) -> Vec<i32> {
        self.children.iter().map(|c| c.pid).collect()
    }

    /// Records that `pid` ended; false if it is not a child.
    pub fn set_ended(&mut self, pid: i32, end: End, times: (u64, u64)) -> bool {
        match self.children.iter_mut().find(|c| c.pid == pid) {
            Some(c) => {
                c.state = State::Ended(end);
                c.times = times;
                // The process handle is not needed any more.
                c.process = None;
                true
            }
            None => false,
        }
    }

    /// Forgets `pid` (reaped without a wait).
    pub fn remove(&mut self, pid: i32) -> Option<Child> {
        let i = self.children.iter().position(|c| c.pid == pid)?;
        Some(self.children.remove(i))
    }

    fn selects(sel: Selector, c: &Child) -> bool {
        match sel {
            Selector::Any => true,
            Selector::Pid(p) => c.pid == p,
            Selector::Group(g) => c.pgid == g,
        }
    }

    /// The first ended child `sel` selects, removed when `reap`.
    pub fn find(&mut self, sel: Selector, reap: bool) -> Found {
        let mut any = false;
        for i in 0..self.children.len() {
            let c = &self.children[i];
            if !Self::selects(sel, c) {
                continue;
            }
            any = true;
            if let State::Ended(end) = c.state {
                let (pid, times) = (c.pid, c.times);
                if reap {
                    self.children.remove(i);
                }
                return Found::Ended { pid, end, times };
            }
        }
        if any { Found::Running } else { Found::None }
    }

    /// The running children `sel` selects.
    pub fn running(&self, sel: Selector) -> Vec<i32> {
        self.children
            .iter()
            .filter(|c| Self::selects(sel, c) && c.state == State::Running)
            .map(|c| c.pid)
            .collect()
    }

    /// Whether any child (running or not) `sel` selects.
    pub fn any(&self, sel: Selector) -> bool {
        self.children.iter().any(|c| Self::selects(sel, c))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table() -> Table {
        let mut t = Table::new();
        t.add(Child::without_process(101, 100, 100, State::Running));
        t.add(Child::without_process(103, 103, 100, State::Running));
        t.add(Child::without_process(105, 100, 100, State::Running));
        t
    }

    #[test]
    fn nothing_ended_is_running_and_no_child_is_none() {
        let mut t = table();
        assert_eq!(t.find(Selector::Any, true), Found::Running);
        assert_eq!(t.find(Selector::Pid(103), true), Found::Running);
        assert_eq!(t.find(Selector::Pid(7), true), Found::None);
        assert_eq!(t.find(Selector::Group(999), true), Found::None);
        assert_eq!(Table::new().find(Selector::Any, true), Found::None);
    }

    #[test]
    fn an_ended_child_is_found_once_when_reaped() {
        let mut t = table();
        assert!(t.set_ended(105, End::Exited(3), (5, 6)));
        assert!(!t.set_ended(7, End::Exited(0), (0, 0)));
        // WNOWAIT leaves it in the table.
        assert_eq!(
            t.find(Selector::Any, false),
            Found::Ended {
                pid: 105,
                end: End::Exited(3),
                times: (5, 6)
            }
        );
        assert_eq!(
            t.find(Selector::Group(100), true),
            Found::Ended {
                pid: 105,
                end: End::Exited(3),
                times: (5, 6)
            }
        );
        assert_eq!(t.find(Selector::Pid(105), true), Found::None);
        assert_eq!(t.pids(), vec![101, 103]);
    }

    #[test]
    fn selectors_choose_by_pid_and_group() {
        let mut t = table();
        t.set_ended(103, End::Exited(0), (0, 0));
        t.set_ended(101, End::Exited(1), (0, 0));
        // Group 100 holds 101 and 105, not 103.
        assert_eq!(
            t.find(Selector::Group(100), true),
            Found::Ended {
                pid: 101,
                end: End::Exited(1),
                times: (0, 0)
            }
        );
        assert_eq!(t.find(Selector::Group(100), true), Found::Running);
        assert_eq!(t.running(Selector::Any), vec![105]);
        assert!(t.any(Selector::Group(103)));
        assert_eq!(
            t.find(Selector::Pid(103), true),
            Found::Ended {
                pid: 103,
                end: End::Exited(0),
                times: (0, 0)
            }
        );
        assert!(!t.any(Selector::Group(103)));
        assert_eq!(t.remove(105).map(|c| c.pid), Some(105));
        assert_eq!(t.find(Selector::Any, true), Found::None);
    }
}
