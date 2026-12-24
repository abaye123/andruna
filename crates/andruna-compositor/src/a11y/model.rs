//! What is known of the views of one Windows window: the nodes the app
//! told, each with the time it did, and the tree they make.
//!
//! The nodes are the app's data. Its child lists make the tree, each node
//! below the first parent that lists it, so that whatever the app says the
//! result is a forest: no node is below itself, none is there twice, none
//! deeper than [`MAX_DEPTH`], and no more than [`MAX_LINKS`] are linked.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use andruna_ipc::accessibility::{Node, ROOT_NODE, Window, flag};

/// A node of a window: the window's accessibility id and the node's. A
/// window's root is [`ROOT_NODE`], whatever id its view has.
pub type Key = (i32, i64);

pub const MAX_DEPTH: usize = 100;
pub const MAX_LINKS: usize = 10_000;
/// How long a node is taken for true when no event says it changed.
pub const MAX_AGE: Duration = Duration::from_secs(1);
/// Nodes linked to nothing are kept up to this many.
const MAX_LOOSE: usize = 2_000;

struct Entry {
    node: Arc<Node>,
    /// What clients were told of it by events, at first what it was when
    /// first seen: a client that reads a change before the app's event
    /// says so must not hide it from the others.
    told: Arc<Node>,
    at: Instant,
    stale: bool,
}

#[derive(Default)]
pub struct Model {
    windows: Option<(Vec<Window>, Instant)>,
    windows_stale: bool,
    entries: HashMap<Key, Entry>,
    /// The parent of each node some node listed.
    parents: HashMap<Key, i64>,
    /// The id each window's root view has.
    roots: HashMap<i32, i64>,
    focus: Option<(Option<Key>, Instant)>,
    /// The tree is full until something goes.
    full: bool,
}

impl Model {
    /// `id` as the key of its node in `window`.
    pub fn key(&self, window: i32, id: i64) -> Key {
        if self.roots.get(&window) == Some(&id) {
            (window, ROOT_NODE)
        } else {
            (window, id)
        }
    }

    pub fn root_known(&self, window: i32) -> bool {
        self.roots.contains_key(&window)
    }

    // Windows.

    pub fn set_windows(&mut self, windows: Vec<Window>, now: Instant) {
        let mut seen = HashSet::new();
        let windows: Vec<Window> = windows.into_iter().filter(|w| seen.insert(w.id)).collect();
        self.entries.retain(|(w, _), _| seen.contains(w));
        self.parents.retain(|(w, _), _| seen.contains(w));
        self.roots.retain(|w, _| seen.contains(w));
        self.full = false;
        self.windows = Some((windows, now));
        self.windows_stale = false;
    }

    /// The windows, top first, and whether that is still taken for true.
    pub fn windows(&self, now: Instant) -> Option<(&[Window], bool)> {
        self.windows.as_ref().map(|(w, at)| {
            (
                &w[..],
                !self.windows_stale && now.saturating_duration_since(*at) < MAX_AGE,
            )
        })
    }

    pub fn windows_changed(&mut self) {
        self.windows_stale = true;
        self.focus = None;
    }

    // Nodes.

    /// Keeps the nodes of an answer about `asked`, which is the first one;
    /// none says the asked one is gone.
    pub fn store(&mut self, asked: Option<Key>, window: i32, nodes: Vec<Node>, now: Instant) {
        let Some(first) = nodes.first() else {
            if let Some(k) = asked {
                self.gone(k);
            }
            return;
        };
        if asked == Some((window, ROOT_NODE)) && first.id != ROOT_NODE {
            let id = first.id;
            if self.roots.insert(window, id) != Some(id) {
                // The window has another root view: nothing kept is below it.
                self.entries.retain(|(w, _), _| *w != window);
                self.parents.retain(|(w, _), _| *w != window);
                self.full = false;
            }
        }
        for n in nodes {
            self.insert(window, n, now);
        }
        if self.entries.len() > self.parents.len() + MAX_LOOSE {
            self.sweep();
        }
    }

    fn insert(&mut self, window: i32, mut n: Node, now: Instant) {
        let key = self.key(window, n.id);
        n.id = key.1;
        if n.flags & flag::PASSWORD != 0 {
            // Not kept, so that nothing can tell it.
            n.text.clear();
            n.selection_start = -1;
            n.selection_end = -1;
        }
        n.parent = if key.1 == ROOT_NODE {
            0
        } else {
            self.key(window, n.parent).1
        };
        if n.labeled_by != 0 {
            n.labeled_by = self.key(window, n.labeled_by).1;
        }
        let mut seen = HashSet::new();
        let root = self.roots.get(&window).copied();
        n.children
            .retain(|c| *c != key.1 && *c != ROOT_NODE && Some(*c) != root && seen.insert(*c));
        if let Some(old) = self.entries.get(&key) {
            let left: Vec<Key> = old
                .node
                .children
                .iter()
                .filter(|c| !seen.contains(c))
                .map(|c| (window, *c))
                .collect();
            for c in left {
                if self.parents.get(&c) == Some(&key.1) {
                    self.parents.remove(&c);
                    self.full = false;
                }
            }
        }
        let children = n.children.clone();
        let node = Arc::new(n);
        let told = self
            .entries
            .get(&key)
            .map_or_else(|| node.clone(), |e| e.told.clone());
        self.entries.insert(
            key,
            Entry {
                node,
                told,
                at: now,
                stale: false,
            },
        );
        self.link(key, &children);
    }

    /// What clients were told of a node.
    pub fn told(&self, k: Key) -> Option<Arc<Node>> {
        self.entries.get(&k).map(|e| e.told.clone())
    }

    pub fn set_told(&mut self, k: Key, node: Arc<Node>) {
        if let Some(e) = self.entries.get_mut(&k) {
            e.told = node;
        }
    }

    fn link(&mut self, parent: Key, children: &[i64]) {
        // Who is above `parent`, with it: none of them can be below it.
        let mut above = HashSet::from([parent.1]);
        let mut at = parent;
        while let Some(p) = self.parents.get(&at) {
            above.insert(*p);
            at = (parent.0, *p);
        }
        if above.len() >= MAX_DEPTH {
            return;
        }
        for c in children {
            let k = (parent.0, *c);
            if above.contains(c) {
                continue;
            }
            match self.parents.get(&k) {
                Some(p) if *p == parent.1 => {}
                Some(p)
                    if self
                        .entries
                        .get(&(parent.0, *p))
                        .is_some_and(|e| e.node.children.contains(c)) => {}
                _ => {
                    if self.parents.len() >= MAX_LINKS && !self.parents.contains_key(&k) {
                        if !self.full {
                            self.sweep();
                            self.full = self.parents.len() >= MAX_LINKS;
                        }
                        if self.full {
                            return;
                        }
                    }
                    self.parents.insert(k, parent.1);
                }
            }
        }
    }

    /// Forgets what no window's root leads to.
    fn sweep(&mut self) {
        let mut reached: HashSet<Key> = HashSet::new();
        let mut next: Vec<Key> = self
            .entries
            .keys()
            .filter(|k| k.1 == ROOT_NODE)
            .copied()
            .collect();
        while let Some(k) = next.pop() {
            if reached.insert(k) {
                next.extend(self.children(k).into_iter().map(|c| (k.0, c)));
            }
        }
        self.entries.retain(|k, _| reached.contains(k));
        self.parents.retain(|k, _| reached.contains(k));
    }

    fn gone(&mut self, k: Key) {
        self.entries.remove(&k);
        if let Some(p) = self.parents.remove(&k)
            && let Some(e) = self.entries.get_mut(&(k.0, p))
        {
            e.stale = true;
        }
        self.full = false;
    }

    /// The node, and whether it is still taken for true.
    pub fn node(&self, k: Key, now: Instant) -> Option<(Arc<Node>, bool)> {
        self.entries.get(&k).map(|e| {
            (
                e.node.clone(),
                !e.stale && now.saturating_duration_since(e.at) < MAX_AGE,
            )
        })
    }

    /// The children of a known node, in its order.
    pub fn children(&self, k: Key) -> Vec<i64> {
        let Some(e) = self.entries.get(&k) else {
            return Vec::new();
        };
        e.node
            .children
            .iter()
            .filter(|c| self.parents.get(&(k.0, **c)) == Some(&k.1))
            .copied()
            .collect()
    }

    pub fn parent(&self, k: Key) -> Option<i64> {
        self.parents.get(&k).copied()
    }

    // The focus.

    pub fn set_focus(&mut self, k: Option<Key>, now: Instant) {
        self.focus = Some((k, now));
    }

    /// The node with the input focus, when it was told lately.
    pub fn focus(&self, now: Instant) -> Option<Option<Key>> {
        self.focus
            .filter(|(_, at)| now.saturating_duration_since(*at) < MAX_AGE)
            .map(|(k, _)| k)
    }

    pub fn focus_changed(&mut self) {
        self.focus = None;
    }

    // Changes.

    /// The node itself changed. False when nothing is known of it.
    pub fn changed(&mut self, k: Key) -> bool {
        match self.entries.get_mut(&k) {
            Some(e) => {
                e.stale = true;
                true
            }
            None => false,
        }
    }

    /// The node and what is below it changed; all of the window when the
    /// node is not known (the app names views the tree leaves out).
    pub fn changed_below(&mut self, k: Key) {
        if !self.entries.contains_key(&k) {
            for (e, v) in &mut self.entries {
                if e.0 == k.0 {
                    v.stale = true;
                }
            }
            return;
        }
        let mut next = vec![k.1];
        while let Some(id) = next.pop() {
            next.extend(self.children((k.0, id)));
            self.changed((k.0, id));
        }
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(id: i64, children: &[i64]) -> Node {
        Node {
            id,
            children: children.to_vec(),
            ..Node::default()
        }
    }

    /// A window 1 whose root is the view 5.
    fn model(root: &[i64], nodes: Vec<Node>) -> Model {
        let mut m = Model::default();
        let mut all = vec![n(5, root)];
        all.extend(nodes);
        m.store(Some((1, ROOT_NODE)), 1, all, Instant::now());
        m
    }

    /// Walks as a client does; panics on a node met twice.
    fn walk(m: &Model) -> Vec<i64> {
        let mut out = Vec::new();
        let mut next = vec![ROOT_NODE];
        while let Some(id) = next.pop() {
            assert!(!out.contains(&id), "{id} twice");
            out.push(id);
            next.extend(m.children((1, id)).into_iter().rev());
        }
        out
    }

    #[test]
    fn the_root_is_known_by_its_own_id_too() {
        let mut m = model(&[1, 2], vec![]);
        m.store(
            None,
            1,
            vec![Node {
                parent: 5,
                labeled_by: 5,
                ..n(1, &[])
            }],
            Instant::now(),
        );
        assert_eq!(m.key(1, 5), (1, ROOT_NODE));
        assert_eq!(m.key(2, 5), (2, 5));
        let (x, fresh) = m.node((1, 1), Instant::now()).unwrap();
        assert_eq!(
            (x.parent, x.labeled_by, fresh),
            (ROOT_NODE, ROOT_NODE, true)
        );
        assert_eq!(walk(&m), [ROOT_NODE, 1, 2]);
    }

    #[test]
    fn whatever_the_app_lists_is_a_tree() {
        // Itself, twice, the root, an ancestor, a node of another parent.
        let m = model(
            &[1, 1, 2, 5],
            vec![n(1, &[1, 3, 5, ROOT_NODE]), n(2, &[3, 4]), n(4, &[2, 6])],
        );
        assert_eq!(walk(&m), [ROOT_NODE, 1, 3, 2, 4, 6]);
        assert_eq!(m.parent((1, 3)), Some(1));
    }

    #[test]
    fn a_chain_ends_and_a_crowd_is_cut() {
        let mut m = model(&[100], vec![]);
        for i in 100..1000 {
            m.store(None, 1, vec![n(i, &[i + 1])], Instant::now());
        }
        assert_eq!(walk(&m).len(), MAX_DEPTH);

        let mut m = model(&(10..1010).collect::<Vec<_>>(), vec![]);
        for i in 10..1010 {
            let first = i * 1000;
            let list: Vec<i64> = (first..first + 1000).collect();
            m.store(None, 1, vec![n(i, &list)], Instant::now());
        }
        assert_eq!(m.parents.len(), MAX_LINKS);
        // Nodes nobody lists do not pile up either.
        for i in 0..20_000 {
            m.store(None, 1, vec![n(-10 - i, &[])], Instant::now());
        }
        assert!(m.entries.len() <= MAX_LINKS + MAX_LOOSE + 1);
    }

    #[test]
    fn a_node_moves_to_the_parent_that_lists_it_now() {
        let mut m = model(&[1, 2], vec![n(1, &[3]), n(2, &[])]);
        let now = Instant::now();
        m.store(None, 1, vec![n(2, &[3])], now);
        assert_eq!(m.parent((1, 3)), Some(1), "still listed by the first");
        m.store(None, 1, vec![n(1, &[]), n(2, &[3])], now);
        assert_eq!(m.parent((1, 3)), Some(2));
        assert_eq!(walk(&m), [ROOT_NODE, 1, 2, 3]);
    }

    #[test]
    fn a_change_reaches_what_is_below_and_no_more() {
        let mut m = model(&[1, 2], vec![n(1, &[3]), n(2, &[]), n(3, &[])]);
        let fresh = |m: &Model, id| m.node((1, id), Instant::now()).unwrap().1;
        m.changed_below((1, 1));
        assert!(!fresh(&m, 1) && !fresh(&m, 3) && fresh(&m, 2) && fresh(&m, ROOT_NODE));
        m.changed_below((1, 77));
        assert!(!fresh(&m, 2) && !fresh(&m, ROOT_NODE));
        assert!(!m.changed((1, 77)));
        // Old is not true either.
        let m = model(&[], vec![]);
        assert!(!m.node((1, ROOT_NODE), Instant::now() + MAX_AGE).unwrap().1);
    }

    #[test]
    fn what_is_gone_goes() {
        let mut m = model(&[1], vec![n(1, &[2]), n(2, &[])]);
        let now = Instant::now();
        m.store(Some((1, 1)), 1, vec![], now);
        assert!(m.node((1, 1), now).is_none());
        assert_eq!(walk(&m), [ROOT_NODE]);
        assert!(
            !m.node((1, ROOT_NODE), now).unwrap().1,
            "its parent changed"
        );
        m.set_windows(
            vec![Window {
                id: 2,
                ..Window::default()
            }],
            now,
        );
        assert!(m.node((1, ROOT_NODE), now).is_none());
        // Another view became the window's root.
        let mut m = model(&[1], vec![n(1, &[])]);
        m.store(Some((1, ROOT_NODE)), 1, vec![n(6, &[7])], now);
        assert_eq!(walk(&m), [ROOT_NODE, 7]);
        assert!(m.node((1, 1), now).is_none());
    }
}
