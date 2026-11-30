//! A path-copying AVL map. Splitting a business-time slice shares its roots.
//! Updating one indexed row copies only its search path and affected value.
//! The value needs its own Arc: copying an ancestor on the path must not
//! copy that ancestor's (potentially large) join group or witness set.
use std::{cmp::Ordering, sync::Arc};

type Link<K, V> = Option<Arc<Node<K, V>>>;
#[derive(Clone)]
struct Node<K, V> {
    key: K,
    value: Arc<V>,
    height: u16,
    left: Link<K, V>,
    right: Link<K, V>,
}
#[derive(Clone)]
pub(super) struct Map<K, V> {
    root: Link<K, V>,
}
impl<K, V> Default for Map<K, V> {
    fn default() -> Self {
        Self { root: None }
    }
}
fn height<K, V>(link: &Link<K, V>) -> u16 {
    link.as_ref().map_or(0, |n| n.height)
}
impl<K, V> Node<K, V> {
    fn measure(&mut self) {
        self.height = 1 + height(&self.left).max(height(&self.right));
    }
}

fn rotate<K: Clone, V: Clone>(link: &mut Link<K, V>, left: bool) {
    let Some(mut root) = link.take() else {
        return;
    };
    let old = Arc::make_mut(&mut root);
    let child = if left { &mut old.right } else { &mut old.left };
    let Some(mut pivot) = child.take() else {
        *link = Some(root);
        return;
    };
    let top = Arc::make_mut(&mut pivot);
    let inner = if left { &mut top.left } else { &mut top.right };
    *child = inner.take();
    old.measure();
    *inner = Some(root);
    top.measure();
    *link = Some(pivot);
}

fn balance<K: Clone, V: Clone>(link: &mut Link<K, V>) {
    let Some(root) = link.as_mut() else {
        return;
    };
    let root = Arc::make_mut(root);
    root.measure();
    let left = height(&root.left);
    let right = height(&root.right);
    if left > right + 1 {
        if root
            .left
            .as_ref()
            .is_some_and(|n| height(&n.right) > height(&n.left))
        {
            rotate(&mut root.left, true);
        }
        rotate(link, false);
    } else if right > left + 1 {
        if root
            .right
            .as_ref()
            .is_some_and(|n| height(&n.left) > height(&n.right))
        {
            rotate(&mut root.right, false);
        }
        rotate(link, true);
    }
}

fn insert<K: Ord + Clone, V: Clone>(link: &mut Link<K, V>, key: K, value: Arc<V>) {
    match link {
        None => {
            *link = Some(Arc::new(Node {
                key,
                value,
                height: 1,
                left: None,
                right: None,
            }))
        }
        Some(node) => {
            let cur = Arc::make_mut(node);
            match key.cmp(&cur.key) {
                Ordering::Less => insert(&mut cur.left, key, value),
                Ordering::Greater => insert(&mut cur.right, key, value),
                Ordering::Equal => {
                    cur.value = value;
                    return;
                }
            }
            balance(link);
        }
    }
}

fn remove<K: Ord + Clone, V: Clone>(link: &mut Link<K, V>, key: &K) {
    let Some(node) = link.as_mut() else {
        return;
    };
    let cur = Arc::make_mut(node);
    match key.cmp(&cur.key) {
        Ordering::Less => remove(&mut cur.left, key),
        Ordering::Greater => remove(&mut cur.right, key),
        Ordering::Equal => {
            if cur.left.is_none() {
                *link = cur.right.take();
                return;
            }
            if cur.right.is_none() {
                *link = cur.left.take();
                return;
            }
            let mut successor = cur.right.as_deref();
            while let Some(n) = successor {
                if n.left.is_none() {
                    cur.key = n.key.clone();
                    cur.value = n.value.clone();
                    break;
                }
                successor = n.left.as_deref();
            }
            remove(&mut cur.right, &cur.key);
        }
    }
    balance(link);
}

impl<K: Ord + Clone, V: Clone> Map<K, V> {
    pub fn is_empty(&self) -> bool {
        self.root.is_none()
    }
    pub fn get(&self, key: &K) -> Option<&V> {
        let mut cursor = self.root.as_deref();
        while let Some(n) = cursor {
            cursor = match key.cmp(&n.key) {
                Ordering::Less => n.left.as_deref(),
                Ordering::Greater => n.right.as_deref(),
                Ordering::Equal => return Some(n.value.as_ref()),
            };
        }
        None
    }
    pub fn get_mut(&mut self, key: &K) -> Option<&mut V> {
        let mut cursor = self.root.as_mut();
        while let Some(node) = cursor {
            let n = Arc::make_mut(node);
            cursor = match key.cmp(&n.key) {
                Ordering::Less => n.left.as_mut(),
                Ordering::Greater => n.right.as_mut(),
                Ordering::Equal => return Some(Arc::make_mut(&mut n.value)),
            };
        }
        None
    }
    pub fn insert(&mut self, key: K, value: V) {
        insert(&mut self.root, key, Arc::new(value));
    }
    pub fn remove(&mut self, key: &K) {
        remove(&mut self.root, key);
    }
    pub fn update_default<R>(&mut self, key: K, update: impl FnOnce(&mut V) -> R) -> R
    where
        V: Default,
    {
        if let Some(v) = self.get_mut(&key) {
            return update(v);
        }
        let mut v = V::default();
        let result = update(&mut v);
        self.insert(key, v);
        result
    }
    pub fn iter(&self) -> impl Iterator<Item = (&K, &V)> {
        let mut path = Vec::new();
        let mut cur = self.root.as_deref();
        std::iter::from_fn(move || {
            while let Some(n) = cur {
                path.push(n);
                cur = n.left.as_deref();
            }
            let n = path.pop()?;
            cur = n.right.as_deref();
            Some((&n.key, n.value.as_ref()))
        })
    }
}

#[derive(Clone)]
pub(super) struct Set<K>(Map<K, ()>);
impl<K> Default for Set<K> {
    fn default() -> Self {
        Self(Map::default())
    }
}
impl<K: Ord + Clone> Set<K> {
    pub fn contains(&self, key: &K) -> bool {
        self.0.get(key).is_some()
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub fn insert(&mut self, key: K) -> bool {
        if self.contains(&key) {
            return false;
        }
        self.0.insert(key, ());
        true
    }
    pub fn remove(&mut self, key: &K) -> bool {
        if !self.contains(key) {
            return false;
        }
        self.0.remove(key);
        true
    }
    pub fn iter(&self) -> impl Iterator<Item = &K> {
        self.0.iter().map(|(key, ())| key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    #[test]
    fn path_copy_matches_ordered_map_including_rotations_and_removals() {
        let mut map = Map::default();
        let mut reference = BTreeMap::new();
        let mut keys = (0..257).cycle().map(|i| (i * 67) % 257);
        let mut saved = vec![];
        for i in 0..3000 {
            let k = keys.next().unwrap();
            if i % 3 != 0 {
                map.insert(k, i);
                reference.insert(k, i);
            } else {
                map.remove(&k);
                reference.remove(&k);
            }
            if i % 400 == 0 {
                saved.push((map.clone(), reference.clone()));
            }
        }
        saved.push((map, reference));
        for (map, expected) in saved {
            assert_eq!(
                map.iter()
                    .map(|(&k, &v)| (k, v))
                    .collect::<BTreeMap<_, _>>(),
                expected
            );
        }
    }
}
