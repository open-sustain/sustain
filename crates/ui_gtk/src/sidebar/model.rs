// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    rc::Rc,
};

use gtk::prelude::*;
use gtk::{gio, glib};
use sustain_app_runtime::{
    ApplicationRuntime, DeviceKind, PlaylistFolderId, PlaylistItem, PlaylistTree, PlaylistTreeNode,
};

/// The icon a sidebar row, or any other list of playlists, shows for `item`.
pub(crate) fn playlist_item_icon(item: PlaylistItem) -> &'static str {
    match item {
        PlaylistItem::Folder(_) => "folder-symbolic",
        PlaylistItem::Playlist(_) => "view-list-symbolic",
        PlaylistItem::SmartPlaylist(_) => "emblem-system-symbolic",
    }
}

/// The icon a sidebar row, or the device's sync page, shows for a sync
/// target of `kind`.
pub(crate) fn device_kind_icon(kind: DeviceKind) -> &'static str {
    match kind {
        DeviceKind::Android => "phone-symbolic",
        DeviceKind::UsbDrive => "drive-removable-media-symbolic",
        DeviceKind::Ipod => "multimedia-player-symbolic",
    }
}

pub(super) fn selected_item(selection: &gtk::SingleSelection) -> Option<PlaylistItem> {
    let row = selection
        .selected_item()
        .and_downcast::<gtk::TreeListRow>()?;
    playlist_item_of(&row.item()?)
}

/// The selected row's item, with its name.
pub(super) fn selected_node(selection: &gtk::SingleSelection) -> Option<PlaylistTreeNode> {
    let object = selection
        .selected_item()
        .and_downcast::<gtk::TreeListRow>()?
        .item()?;
    let boxed = object.downcast_ref::<glib::BoxedAnyObject>()?;
    boxed
        .try_borrow::<PlaylistTreeNode>()
        .ok()
        .map(|node| node.clone())
}

pub(super) fn select_item(selection: &gtk::SingleSelection, target: PlaylistItem) -> bool {
    let position = row_position(selection, target);
    selection.set_selected(position.unwrap_or(gtk::INVALID_LIST_POSITION));
    position.is_some()
}

/// The position of `target`'s row among the tree's visible rows.
pub(super) fn row_position(rows: &impl IsA<gio::ListModel>, target: PlaylistItem) -> Option<u32> {
    (0..rows.n_items()).find(|&position| {
        rows.item(position)
            .and_downcast::<gtk::TreeListRow>()
            .and_then(|row| row.item())
            .and_then(|object| playlist_item_of(&object))
            == Some(target)
    })
}

/// The sidebar item a list row is bound to right now. Row controllers
/// hold their list item weakly, since the item owns the row's widgets.
pub(super) fn bound_tree_node(
    list_item: &glib::WeakRef<gtk::ListItem>,
) -> Option<PlaylistTreeNode> {
    let object = bound_row_object(list_item)?;
    let boxed = object.downcast_ref::<glib::BoxedAnyObject>()?;
    boxed
        .try_borrow::<PlaylistTreeNode>()
        .ok()
        .map(|item| item.clone())
}

/// The playlist item a list row is bound to right now.
pub(super) fn bound_playlist_item(
    list_item: &glib::WeakRef<gtk::ListItem>,
) -> Option<PlaylistItem> {
    playlist_item_of(&bound_row_object(list_item)?)
}

fn bound_row_object(list_item: &glib::WeakRef<gtk::ListItem>) -> Option<glib::Object> {
    list_item
        .upgrade()?
        .item()
        .and_downcast::<gtk::TreeListRow>()?
        .item()
}

/// The playlist item a tree row's inner object stands for.
pub(super) fn playlist_item_of(object: &glib::Object) -> Option<PlaylistItem> {
    let boxed = object.downcast_ref::<glib::BoxedAnyObject>()?;
    let sidebar_item = boxed.try_borrow::<PlaylistTreeNode>().ok()?;
    Some(sidebar_item.item)
}

/// The sidebar's playlist tree. Built once; [`Self::update`] brings it in
/// line with the runtime in place, so the list keeps its scroll position
/// and the folders the user collapsed stay collapsed.
pub(super) struct SidebarTree {
    model: gtk::TreeListModel,
    root: gio::ListStore,
    snapshot: Rc<RefCell<PlaylistTree>>,
    /// The child store of each folder whose row is expanded. The tree
    /// creates one when a folder expands and drops it when it collapses.
    folder_stores: Rc<RefCell<HashMap<PlaylistFolderId, glib::WeakRef<gio::ListStore>>>>,
    /// The folders folded shut. A folder the tree shows no row for keeps
    /// its place here: the library loads after the window opens, so the
    /// folders a session left folded are named before any of them has a
    /// row.
    folded: RefCell<HashSet<PlaylistFolderId>>,
}

impl SidebarTree {
    pub(super) fn new(runtime: &ApplicationRuntime) -> Self {
        Self::with_snapshot(runtime.playlist_tree())
    }

    fn with_snapshot(snapshot: PlaylistTree) -> Self {
        let snapshot = Rc::new(RefCell::new(snapshot));
        let root = list_store_for(snapshot.borrow().children(None));
        let folder_stores: Rc<RefCell<HashMap<_, glib::WeakRef<gio::ListStore>>>> = Rc::default();
        let model = {
            let snapshot = snapshot.clone();
            let folder_stores = folder_stores.clone();
            gtk::TreeListModel::new(root.clone(), false, true, move |object| {
                let folder_id = folder_of(object)?;
                let store = list_store_for(snapshot.borrow().children(Some(folder_id)));
                folder_stores
                    .borrow_mut()
                    .insert(folder_id, store.downgrade());
                Some(store.upcast())
            })
        };
        Self {
            model,
            root,
            snapshot,
            folder_stores,
            folded: RefCell::default(),
        }
    }

    pub(super) fn model(&self) -> &gtk::TreeListModel {
        &self.model
    }

    /// Bring the tree in line with the runtime's folders, playlists, and
    /// smart playlists. Each level changes by one splice over the span
    /// that differs, so rows outside it keep their widgets.
    pub(super) fn update(&self, runtime: &ApplicationRuntime) {
        self.apply(runtime.playlist_tree());
    }

    fn apply(&self, snapshot: PlaylistTree) {
        self.note_shown_folds();
        // A deleted folder is forgotten: another can be given its id.
        let deleted = folders_in(&self.snapshot.borrow())
            .difference(&folders_in(&snapshot))
            .copied()
            .collect::<Vec<_>>();
        for folder_id in deleted {
            self.folded.borrow_mut().remove(&folder_id);
        }
        *self.snapshot.borrow_mut() = snapshot;

        let root_items = self.snapshot.borrow().children(None).to_vec();
        splice_to(&self.root, &root_items);
        // Folders the root splice (re)created built their stores from the
        // new snapshot; the ones it kept still hold the old contents.
        let expanded_folders: Vec<(PlaylistFolderId, gio::ListStore)> = {
            let mut folder_stores = self.folder_stores.borrow_mut();
            folder_stores.retain(|_, store| store.upgrade().is_some());
            folder_stores
                .iter()
                .filter_map(|(folder_id, store)| Some((*folder_id, store.upgrade()?)))
                .collect()
        };
        for (folder_id, store) in expanded_folders {
            let items = self.snapshot.borrow().children(Some(folder_id)).to_vec();
            splice_to(&store, &items);
        }

        // A folder row the splice created comes expanded.
        self.fold_rows();
    }

    /// The folders folded shut.
    pub(super) fn collapsed_folders(&self) -> HashSet<PlaylistFolderId> {
        self.note_shown_folds();
        self.folded.borrow().clone()
    }

    /// Fold `folders` shut, now for those with a row and as its row
    /// appears for the others.
    pub(super) fn collapse(&self, folders: &HashSet<PlaylistFolderId>) {
        self.folded.borrow_mut().extend(folders);
        self.fold_rows();
    }

    /// Whether `target` exists anywhere in the tree, visible or inside a
    /// collapsed folder.
    pub(super) fn contains(&self, target: PlaylistItem) -> bool {
        self.snapshot.borrow().ancestors(target).is_some()
    }

    /// Expand only the ancestor folders of `target` (outermost first) so its
    /// row becomes visible in the tree model, leaving unrelated collapsed
    /// folders folded shut. Returns `false` without changing any folder fold
    /// when `target` is not in the tree.
    pub(super) fn expand_ancestors(&self, target: PlaylistItem) -> bool {
        let Some(ancestors) = self.snapshot.borrow().ancestors(target) else {
            return false;
        };
        self.note_shown_folds();
        {
            let mut folded = self.folded.borrow_mut();
            for folder_id in &ancestors {
                folded.remove(folder_id);
            }
        }
        for folder_id in ancestors {
            if let Some(position) = row_position(&self.model, PlaylistItem::Folder(folder_id))
                && let Some(row) = self.model.row(position)
                && !row.is_expanded()
            {
                row.set_expanded(true);
            }
        }
        // `TreeListModel` has `autoexpand = true`, so expanding an ancestor
        // pops open any folded child folders inside it; fold those back shut
        // while keeping `target`'s ancestors open.
        self.fold_rows();
        true
    }

    /// Take each folder row the tree shows as the user left it, folded or
    /// open.
    fn note_shown_folds(&self) {
        let mut folded = self.folded.borrow_mut();
        for row in (0..self.model.n_items()).filter_map(|position| self.model.row(position)) {
            let Some(folder_id) = row.item().and_then(|object| folder_of(&object)) else {
                continue;
            };
            if row.is_expanded() {
                folded.remove(&folder_id);
            } else {
                folded.insert(folder_id);
            }
        }
    }

    /// Fold shut the rows of the folders folded.
    fn fold_rows(&self) {
        let folded = self.folded.borrow();
        // Collapsing a row removes its children after it, so the walk
        // re-reads the length as it goes.
        let mut position = 0;
        while let Some(row) = self.model.row(position) {
            if row.is_expanded()
                && row
                    .item()
                    .and_then(|object| folder_of(&object))
                    .is_some_and(|folder_id| folded.contains(&folder_id))
            {
                row.set_expanded(false);
            }
            position += 1;
        }
    }
}

/// Every folder of `tree`.
fn folders_in(tree: &PlaylistTree) -> HashSet<PlaylistFolderId> {
    tree.depth_first()
        .into_iter()
        .filter_map(|node| match node.item {
            PlaylistItem::Folder(folder_id) => Some(folder_id),
            PlaylistItem::Playlist(_) | PlaylistItem::SmartPlaylist(_) => None,
        })
        .collect()
}

fn folder_of(object: &glib::Object) -> Option<PlaylistFolderId> {
    match playlist_item_of(object)? {
        PlaylistItem::Folder(folder_id) => Some(folder_id),
        PlaylistItem::Playlist(_) | PlaylistItem::SmartPlaylist(_) => None,
    }
}

fn list_store_for(items: &[PlaylistTreeNode]) -> gio::ListStore {
    let store = gio::ListStore::new::<glib::BoxedAnyObject>();
    for item in items {
        store.append(&glib::BoxedAnyObject::new(item.clone()));
    }
    store
}

/// Make `store` hold `target` with a single splice: the leading and
/// trailing items it already shares with `target` stay, the span between
/// them is replaced.
fn splice_to(store: &gio::ListStore, target: &[PlaylistTreeNode]) {
    let current: Vec<PlaylistTreeNode> = store
        .iter::<glib::BoxedAnyObject>()
        .filter_map(Result::ok)
        .filter_map(|boxed| {
            boxed
                .try_borrow::<PlaylistTreeNode>()
                .ok()
                .map(|item| item.clone())
        })
        .collect();
    let (removed, added) = differing_span(&current, target);
    if removed.is_empty() && added.is_empty() {
        return;
    }
    let replacements: Vec<glib::BoxedAnyObject> = target[added.clone()]
        .iter()
        .map(|item| glib::BoxedAnyObject::new(item.clone()))
        .collect();
    store.splice(removed.start as u32, removed.len() as u32, &replacements);
}

/// The span of `current` to replace, and the span of `target` to replace
/// it with, leaving the longest shared prefix and suffix in place.
fn differing_span(
    current: &[PlaylistTreeNode],
    target: &[PlaylistTreeNode],
) -> (std::ops::Range<usize>, std::ops::Range<usize>) {
    let prefix = current
        .iter()
        .zip(target)
        .take_while(|(current, target)| current == target)
        .count();
    let suffix = current[prefix..]
        .iter()
        .rev()
        .zip(target[prefix..].iter().rev())
        .take_while(|(current, target)| current == target)
        .count();
    (
        prefix..current.len() - suffix,
        prefix..target.len() - suffix,
    )
}

#[cfg(test)]
mod tests {
    use sustain_app_runtime::{Playlist, PlaylistFolder, PlaylistId};

    use super::*;

    fn folder(
        id: i64,
        name: &str,
        parent: Option<PlaylistFolderId>,
        position: u32,
    ) -> PlaylistFolder {
        PlaylistFolder {
            id: PlaylistFolderId::new(id).expect("positive folder id"),
            name: name.to_owned(),
            parent_folder_id: parent,
            position,
        }
    }

    fn playlist(id: i64, name: &str, parent: Option<PlaylistFolderId>, position: u32) -> Playlist {
        Playlist {
            id: PlaylistId::new(id).expect("positive playlist id"),
            name: name.to_owned(),
            parent_folder_id: parent,
            position,
            entries: Vec::new(),
        }
    }

    fn named(item: PlaylistItem, name: &str) -> PlaylistTreeNode {
        PlaylistTreeNode {
            name: name.to_owned(),
            item,
        }
    }

    #[test]
    fn differing_span_leaves_the_shared_prefix_and_suffix() {
        let id = |id| PlaylistItem::Playlist(PlaylistId::new(id).expect("positive id"));
        let [a, b, c, d] = [1, 2, 3, 4].map(|n| named(id(n), &n.to_string()));
        let b_renamed = named(b.item, "renamed");
        let current = [a.clone(), b.clone(), c.clone(), d.clone()];

        assert_eq!(differing_span(&current, &current), (4..4, 4..4));
        assert_eq!(
            differing_span(&current, &[a.clone(), b_renamed, c.clone(), d.clone()]),
            (1..2, 1..2),
            "a rename replaces only its row"
        );
        assert_eq!(
            differing_span(&current, &[a.clone(), c.clone(), d.clone()]),
            (1..2, 1..1),
            "a deletion removes only its row"
        );
        assert_eq!(
            differing_span(
                &current,
                &[a.clone(), b.clone(), c.clone(), d.clone(), a.clone()]
            ),
            (4..4, 4..5),
            "an addition inserts only its row"
        );
        assert_eq!(
            differing_span(&current, &[a, c, d, b]),
            (1..4, 1..4),
            "a move replaces the rows it moved across"
        );
    }

    fn row_names(tree: &SidebarTree) -> Vec<String> {
        (0..tree.model().n_items())
            .filter_map(|position| tree.model().row(position)?.item())
            .filter_map(|object| {
                let boxed = object.downcast::<glib::BoxedAnyObject>().ok()?;
                let name = boxed.try_borrow::<PlaylistTreeNode>().ok()?.name.clone();
                Some(name)
            })
            .collect()
    }

    /// The library loads after the window opens: the folders a session
    /// left folded are named to a tree that has no row yet, and fold as
    /// their rows appear. A deleted folder is forgotten with its id.
    #[test]
    fn folders_named_before_they_have_a_row_fold_as_it_appears() {
        crate::test_support::with_gtk(|| {
            let mixes = folder(1, "Mixes", None, 0);
            let other = folder(2, "Other", None, 1);
            let loaded = |folders: &[PlaylistFolder]| {
                PlaylistTree::new(
                    folders,
                    &[
                        playlist(1, "Inside", Some(mixes.id), 0),
                        playlist(2, "Deep", Some(other.id), 0),
                    ],
                    &[],
                )
            };
            let tree = SidebarTree::with_snapshot(PlaylistTree::new(&[], &[], &[]));
            tree.collapse(&HashSet::from([other.id]));
            assert_eq!(
                tree.collapsed_folders(),
                HashSet::from([other.id]),
                "closing before the library loads keeps what the session left"
            );

            tree.apply(loaded(&[mixes.clone(), other.clone()]));
            assert_eq!(row_names(&tree), ["Mixes", "Inside", "Other"]);
            assert_eq!(tree.collapsed_folders(), HashSet::from([other.id]));

            // The user opens Other and folds Mixes.
            let row = |position| tree.model().row(position).expect("a folder row");
            row(2).set_expanded(true);
            row(0).set_expanded(false);
            assert_eq!(tree.collapsed_folders(), HashSet::from([mixes.id]));

            tree.apply(loaded(std::slice::from_ref(&other)));
            assert_eq!(tree.collapsed_folders(), HashSet::new());
            tree.apply(loaded(&[mixes.clone(), other.clone()]));
            assert_eq!(
                row_names(&tree),
                ["Mixes", "Inside", "Other", "Deep"],
                "a folder given a deleted one's id comes open"
            );
        });
    }

    /// An update changes only the rows that differ: the rest keep their
    /// objects (and so their widgets), and a folder the user collapsed
    /// stays collapsed even when the update recreates its row.
    #[test]
    fn an_update_keeps_unchanged_rows_and_collapsed_folders() {
        crate::test_support::with_gtk(|| {
            let mixes = folder(1, "Mixes", None, 1);
            let snapshot = |inside_name: &str, other_position: u32, four_position: u32| {
                let other = folder(2, "Other", None, other_position);
                PlaylistTree::new(
                    &[mixes.clone(), other.clone()],
                    &[
                        playlist(1, "One", None, 0),
                        playlist(2, inside_name, Some(mixes.id), 0),
                        playlist(3, "Deep", Some(other.id), 0),
                        playlist(4, "Four", None, four_position),
                    ],
                    &[],
                )
            };
            let tree = SidebarTree::with_snapshot(snapshot("Inside", 2, 3));
            assert_eq!(
                row_names(&tree),
                ["One", "Mixes", "Inside", "Other", "Deep", "Four"]
            );
            let first_row_item = tree.model().row(0).and_then(|row| row.item());
            tree.model()
                .row(3)
                .expect("the Other folder row")
                .set_expanded(false);

            // Rename the playlist inside Mixes; move Four above Other.
            tree.apply(snapshot("Renamed", 3, 2));

            assert_eq!(
                row_names(&tree),
                ["One", "Mixes", "Renamed", "Four", "Other"],
                "Other was recreated by the move and stays collapsed"
            );
            assert_eq!(
                tree.model().row(0).and_then(|row| row.item()),
                first_row_item,
                "an unchanged row keeps its object"
            );
        });
    }

    #[test]
    fn expand_ancestors_opens_only_the_targets_path_and_keeps_unrelated_folds() {
        crate::test_support::with_gtk(|| {
            let outer = folder(1, "Outer", None, 0);
            let inner = folder(2, "Inner", Some(outer.id), 0);
            let nested_sibling = folder(3, "Nested Sibling", Some(outer.id), 1);
            let top_sibling = folder(4, "Top Sibling", None, 1);
            let target = playlist(10, "Target", Some(inner.id), 0);
            let hidden_nested = playlist(11, "Hidden Nested", Some(nested_sibling.id), 0);
            let hidden_top = playlist(12, "Hidden Top", Some(top_sibling.id), 0);

            let tree = SidebarTree::with_snapshot(PlaylistTree::new(
                &[
                    outer.clone(),
                    inner.clone(),
                    nested_sibling.clone(),
                    top_sibling.clone(),
                ],
                &[target.clone(), hidden_nested, hidden_top],
                &[],
            ));
            tree.collapse(&HashSet::from([
                outer.id,
                inner.id,
                nested_sibling.id,
                top_sibling.id,
            ]));
            assert_eq!(row_names(&tree), ["Outer", "Top Sibling"]);

            // Missing item leaves every fold untouched.
            let missing = PlaylistItem::Playlist(PlaylistId::new(999).expect("positive id"));
            assert!(!tree.contains(missing));
            assert!(!tree.expand_ancestors(missing));
            assert_eq!(row_names(&tree), ["Outer", "Top Sibling"]);

            let target_item = PlaylistItem::Playlist(target.id);
            assert!(tree.contains(target_item));
            assert!(tree.expand_ancestors(target_item));
            assert_eq!(
                row_names(&tree),
                ["Outer", "Inner", "Target", "Nested Sibling", "Top Sibling"],
                "only Outer and Inner opened; Nested Sibling and Top Sibling stayed folded"
            );
            assert!(row_position(tree.model(), target_item).is_some());
            assert_eq!(
                tree.collapsed_folders(),
                HashSet::from([nested_sibling.id, top_sibling.id])
            );
        });
    }
}
