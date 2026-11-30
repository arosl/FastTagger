//! What is ticked in the keyword panel for the selected photos, and not staged yet. The rules of the
//! lists, of a tick and of what "Change" stages are the core's ([`fasttagger_core::keywords`]); this
//! module keeps the ticks of the user while the photos or the lists are read again.

use fasttagger_core::engine::SelectionField;
use fasttagger_core::keywords::{Chooser, Kind, Library, Options, Row};
use fasttagger_core::model::EditAction;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

/// How many keywords "Used last" remembers.
pub const USED_LAST: usize = 14;

/// The ticks for one field of some photos.
#[derive(Debug, Clone)]
pub struct Choice {
    pub field: SelectionField,
    pub photos: Vec<PathBuf>,
    pub chooser: Chooser,
    /// The ticks, the `+` field and the values when the photos were read last: what differs from
    /// them is the user's.
    opened: Vec<bool>,
    opened_extra: String,
    opened_values: Vec<String>,
    values: Vec<String>,
    /// The keywords that some of the photos hold, and not all, each with its value.
    some: HashMap<usize, String>,
    /// Those of these values that are to be taken out of the photos that hold them.
    taken: Vec<String>,
}

/// What the user has done to a choice: the ticks that differ, the `+` field when it was edited, and
/// the values that go from the photos that hold them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Touched {
    /// The lists that the places of the ticks are in.
    fingerprint: String,
    ticks: Vec<(usize, bool)>,
    /// The values of the choice: what is ticked, on lists that are not those any more.
    values: Vec<String>,
    /// The `+` field as it was read, and as it was edited.
    extra: Option<(String, String)>,
    taken: Vec<String>,
}

/// The keywords of a `+` field.
fn items(extra: &str) -> impl Iterator<Item = &str> {
    extra.split(';').map(str::trim).filter(|item| !item.is_empty())
}

fn join<'a>(items: impl Iterator<Item = &'a str>) -> String {
    let mut text: String = items.map(|item| format!("{item}; ")).collect();
    text.truncate(text.trim_end().len());
    text
}

impl Choice {
    /// The choice as the photos hold the field.
    pub fn open(field: SelectionField, photos: Vec<PathBuf>, library: &Library, options: Options) -> Choice {
        let chooser = Chooser::open(library, &field.common, field.hierarchical, options);
        let values = chooser.values(library);
        let some = field
            .held
            .iter()
            .filter(|value| !field.common.contains(value))
            .flat_map(|value| {
                let nodes = nodes_of(library, value, field.hierarchical);
                nodes.into_iter().map(|node| (node, value.clone()))
            })
            .collect();
        Choice {
            some,
            taken: Vec::new(),
            field,
            photos,
            opened: chooser.checked.clone(),
            opened_extra: chooser.extra.clone(),
            opened_values: values.clone(),
            values,
            chooser,
        }
    }

    /// Something is ticked, unticked or typed that the photos do not hold.
    pub fn changed(&self) -> bool {
        self.values != self.opened_values || !self.taken.is_empty()
    }

    /// The keywords that a Change would bring in, and those that it would take out.
    pub fn difference(&self) -> (Vec<&str>, Vec<&str>) {
        let only_in = |these: &'_ [String], those: &'_ [String]| -> Vec<usize> {
            (0..these.len()).filter(|at| !those.contains(&these[*at])).collect()
        };
        let added = only_in(&self.values, &self.opened_values);
        let removed = only_in(&self.opened_values, &self.values);
        let removed = removed.into_iter().map(|at| self.opened_values[at].as_str());
        (
            added.into_iter().map(|at| self.values[at].as_str()).collect(),
            removed.chain(self.taken.iter().map(String::as_str)).collect(),
        )
    }

    /// The keywords that the photos have in common now.
    pub fn held(&self) -> &[String] {
        &self.opened_values
    }

    /// Works out the values after the chooser was changed.
    pub fn update(&mut self, library: &Library) {
        self.values = self.chooser.values(library);
    }

    /// Ticks or unticks a keyword. One that only some of the photos hold is ticked for all of them,
    /// then taken out of those that hold it, and then as it was.
    pub fn toggle(&mut self, library: &Library, node: usize) {
        let some = self.some.get(&node).cloned();
        let ticked = self.chooser.checked.get(node) == Some(&true);
        match some {
            Some(value) if !ticked && self.taken.contains(&value) => self.taken.retain(|taken| *taken != value),
            Some(value) if ticked => {
                self.chooser.toggle(library, node);
                self.taken.push(value);
            }
            _ => self.chooser.toggle(library, node),
        }
        self.update(library);
    }

    /// Takes a value out: its boxes are unticked, or it goes from the `+` field. One that only some
    /// of the photos hold goes from those, or stays after all.
    pub fn untick(&mut self, library: &Library, value: &str) {
        if self.held_by_some().any(|held| held == value) && !self.values.iter().any(|now| now == value) {
            if self.is_taken(value) {
                self.taken.retain(|taken| taken != value);
            } else {
                self.taken.push(value.to_string());
            }
            return;
        }
        let mut found = false;
        for node in nodes_of(library, value, self.field.hierarchical) {
            if self.chooser.checked.get(node) == Some(&true) {
                self.chooser.checked[node] = false;
                found = true;
            }
        }
        if !found {
            self.chooser.extra = join(items(&self.chooser.extra).filter(|item| *item != value));
        }
        self.update(library);
    }

    /// Back to what the photos hold.
    pub fn reset(&mut self, library: &Library) {
        self.chooser.checked.clone_from(&self.opened);
        self.chooser.extra.clone_from(&self.opened_extra);
        self.taken.clear();
        self.update(library);
    }

    /// What "Change" stages.
    pub fn actions(&self, library: &Library) -> Vec<EditAction> {
        let mut actions = self
            .chooser
            .actions(library, &self.field.common, self.field.mixed || !self.taken.is_empty());
        if !self.taken.is_empty() {
            // One action that takes out, with what the photos hold in common and what some hold.
            let removed = actions.iter_mut().find_map(|action| match action {
                EditAction::Remove(values) => Some(values),
                _ => None,
            });
            match removed {
                Some(values) => values.extend(self.taken.iter().cloned()),
                None => actions.push(EditAction::Remove(self.taken.clone())),
            }
        }
        actions
    }

    /// This value is to be taken out of the photos that hold it.
    pub fn is_taken(&self, value: &str) -> bool {
        self.taken.iter().any(|taken| taken == value)
    }

    /// The nodes that are ticked and were not.
    pub fn newly_ticked(&self) -> Vec<usize> {
        (0..self.opened.len())
            .filter(|node| self.chooser.checked[*node] && !self.opened[*node])
            .collect()
    }

    /// The change is on its way to be staged: until the photos are read again, what they will hold
    /// is what is ticked. What is ticked from now on is another change.
    pub fn sent(&mut self) -> Touched {
        let touched = self.touched();
        self.opened.clone_from(&self.chooser.checked);
        self.opened_extra.clone_from(&self.chooser.extra);
        self.opened_values.clone_from(&self.values);
        self.field.common.clone_from(&self.values);
        let taken = std::mem::take(&mut self.taken);
        self.field.held.retain(|value| !taken.contains(value));
        self.some.retain(|_, value| !taken.contains(value));
        touched
    }

    pub fn touched(&self) -> Touched {
        Touched {
            fingerprint: self.chooser.fingerprint.clone(),
            ticks: (0..self.opened.len())
                .filter(|node| self.chooser.checked[*node] != self.opened[*node])
                .map(|node| (node, self.chooser.checked[node]))
                .collect(),
            values: self.values.clone(),
            extra: (self.chooser.extra != self.opened_extra)
                .then(|| (self.opened_extra.clone(), self.chooser.extra.clone())),
            taken: self.taken.clone(),
        }
    }

    /// Puts what the user did onto this choice. On other lists than those it was done on, the places of
    /// its ticks are those of other keywords: what is ticked is carried over by its values, as
    /// [`Choice::on_lists`] does.
    pub fn touch(&mut self, library: &Library, touched: &Touched) {
        if touched.fingerprint != self.chooser.fingerprint {
            self.carry(library, &touched.values);
        } else {
            self.touch_ticks(touched);
        }
        // What none of the photos hold any more has not to go.
        for value in &touched.taken {
            if self.field.held.contains(value) && !self.taken.contains(value) {
                self.taken.push(value.clone());
            }
        }
        self.update(library);
    }

    /// The ticks and the `+` field of a choice on the same lists.
    fn touch_ticks(&mut self, touched: &Touched) {
        for (node, ticked) in &touched.ticks {
            if let Some(tick) = self.chooser.checked.get_mut(*node) {
                *tick = *ticked;
            }
        }
        if let Some((was, edited)) = &touched.extra {
            self.chooser.extra = if *was == self.opened_extra {
                // As it was typed, to the letter.
                edited.clone()
            } else {
                // The photos hold other keywords that are in no list now: what the user typed in
                // comes to them, and what was taken out goes.
                let gone: Vec<&str> = items(was)
                    .filter(|item| items(edited).all(|now| now != *item))
                    .collect();
                let kept: Vec<&str> = items(&self.opened_extra).filter(|item| !gone.contains(item)).collect();
                let new = items(edited).filter(|item| items(was).all(|old| old != *item) && !kept.contains(item));
                join(kept.iter().copied().chain(new))
            };
        }
    }

    /// Ticks the keywords of these values, and puts those that are in no list into the `+` field.
    fn carry(&mut self, library: &Library, values: &[String]) {
        let mut field = self.field.clone();
        field.common = values.to_vec();
        let ticked = Choice::open(field, self.photos.clone(), library, self.chooser.options);
        self.chooser.checked = ticked.chooser.checked;
        self.chooser.extra = ticked.chooser.extra;
    }

    /// The same choice after the photos were read again. What the user has done to it stays.
    pub fn read_again(&self, field: SelectionField, library: &Library) -> Choice {
        let mut now = Choice::open(field, self.photos.clone(), library, self.chooser.options);
        if now.chooser.fingerprint == self.chooser.fingerprint {
            now.chooser.expanded.clone_from(&self.chooser.expanded);
            now.touch(library, &self.touched());
        }
        now
    }

    /// The same choice after a change of it was refused, with the photos as they were read again: the
    /// refused change is the user's again, and what was done since it was sent comes after it. The lists
    /// may have changed while it was on its way.
    pub fn taken_back(&self, field: SelectionField, library: &Library, refused: &Touched) -> Choice {
        let mut now = Choice::open(field, self.photos.clone(), library, self.chooser.options);
        if now.chooser.fingerprint == self.chooser.fingerprint {
            now.chooser.expanded.clone_from(&self.chooser.expanded);
        }
        now.touch(library, refused);
        now.touch(library, &self.touched());
        now
    }

    /// The same choice on other lists: what is ticked is carried over by its values.
    pub fn on_lists(&self, library: &Library) -> Choice {
        let mut now = Choice::open(self.field.clone(), self.photos.clone(), library, self.chooser.options);
        if self.changed() {
            now.carry(library, &self.values);
            now.taken.clone_from(&self.taken);
            now.update(library);
        }
        now
    }

    /// Exactly these branches are open: the tree stays as the user left it when other photos are
    /// selected, and does not jump to what they hold.
    pub fn unfold(&mut self, open: &HashSet<usize>) {
        for (node, expanded) in self.chooser.expanded.iter_mut().enumerate() {
            *expanded = open.contains(&node);
        }
    }

    /// Some of the photos hold this keyword, and not all.
    pub fn some_hold(&self, node: usize) -> bool {
        self.some.get(&node).is_some_and(|value| !self.is_taken(value))
    }

    /// It is to be taken out of the photos that hold it.
    pub fn goes_from_some(&self, node: usize) -> bool {
        self.some.get(&node).is_some_and(|value| self.is_taken(value))
    }

    /// The values that some of the photos hold, and not all.
    pub fn held_by_some(&self) -> impl Iterator<Item = &String> {
        let common = &self.field.common;
        self.field.held.iter().filter(move |value| !common.contains(value))
    }

    /// The photos held this keyword when they were read last.
    pub fn was_ticked(&self, node: usize) -> bool {
        self.opened.get(node) == Some(&true)
    }
}

/// The branches that are open in lists that were read for the first time: all of short lists, else
/// what is under the categories at the top.
pub fn first_unfolded(library: &Library) -> HashSet<usize> {
    const SHORT: usize = 40;
    let short = library.nodes.len() <= SHORT;
    (0..library.nodes.len())
        .filter(|node| {
            let entry = &library.nodes[*node];
            !entry.children.is_empty() && (short || (entry.kind == Kind::Category && entry.parent.is_none()))
        })
        .collect()
}

/// The nodes that a value of a field belongs to, as the chooser matches them.
pub fn nodes_of(library: &Library, value: &str, hierarchical: bool) -> Vec<usize> {
    (0..library.nodes.len())
        .filter(|node| library.can_choose(*node))
        .filter(|node| {
            if !hierarchical {
                return library.nodes[*node].text == value;
            }
            let path = |categories: bool| -> String {
                let names: Vec<&str> = library
                    .chain(*node)
                    .iter()
                    .map(|part| &library.nodes[*part])
                    .filter(|part| categories || part.kind == Kind::Keyword)
                    .map(|part| part.text.as_str())
                    .collect();
                names.join("|")
            };
            path(false) == value || path(true) == value
        })
        .collect()
}

/// The names from the top down to a node: how "Used last" knows it when the lists change.
pub fn path_of(library: &Library, node: usize) -> Vec<String> {
    library
        .chain(node)
        .into_iter()
        .map(|part| library.nodes[part].text.clone())
        .collect()
}

/// Every keyword that can be chosen, by its path.
pub fn paths(library: &Library) -> HashMap<Vec<String>, usize> {
    (0..library.nodes.len())
        .filter(|node| library.can_choose(*node))
        .map(|node| (path_of(library, node), node))
        .collect()
}

/// Puts these keywords in front of the ones that were used before.
pub fn remember(used: &mut Vec<Vec<String>>, now: Vec<Vec<String>>) {
    used.retain(|path| !now.contains(path));
    used.splice(0..0, now);
    used.truncate(USED_LAST);
}

/// The rows of the tree: those that are not folded away, or, with a search, the keywords that match
/// it, with what is above them, and what is below them as far as it is open. Nothing that the user
/// folded is unfolded for good by a search.
pub fn rows(library: &Library, chooser: &Chooser, search: &str) -> Vec<Row> {
    let wanted = search.trim().to_lowercase();
    if wanted.is_empty() {
        return chooser.rows(library);
    }
    let count = library.nodes.len();
    let mut view = chooser.clone();
    let mut kept = vec![false; count];
    for node in 0..count {
        if !matches(library, node, &wanted) {
            continue;
        }
        for above in library.chain(node) {
            kept[above] = true;
            if above != node {
                view.expanded[above] = true;
            }
        }
        // What is below a match belongs to it.
        let mut below = library.nodes[node].children.clone();
        while let Some(child) = below.pop() {
            kept[child] = true;
            below.extend(&library.nodes[child].children);
        }
    }
    let mut rows = view.rows(library);
    rows.retain(|row| kept.get(row.node) == Some(&true));
    rows
}

/// Whether a search (in lower case) finds this category, keyword or one of its synonyms.
pub fn matches(library: &Library, node: usize, wanted: &str) -> bool {
    let entry = &library.nodes[node];
    entry.text.to_lowercase().contains(wanted)
        || entry
            .synonyms
            .iter()
            .any(|synonym| synonym.to_lowercase().contains(wanted))
}

#[cfg(test)]
mod tests {
    use super::*;
    use fasttagger_core::keywords::parse;
    use fasttagger_core::model::FieldValue;
    use fasttagger_core::plan::TagKind;

    const LIST: &str =
        "[places]\n\tUSA\n\t\tCalifornia\n\t\t\tLa Jolla\n\t\tWyoming\nnature\n\tgeyser\n\t\t{hot spring}\n\ttree\n";

    fn library(text: &str) -> Library {
        Library::build(&[parse("list.txt", text.as_bytes())])
    }

    fn field(common: &[&str], mixed: bool) -> SelectionField {
        SelectionField {
            field_id: "keywords".to_string(),
            label: "Keywords".to_string(),
            kind: TagKind::List,
            multiline: false,
            hierarchical: false,
            text: String::new(),
            staged_text: None,
            mixed,
            keywords: true,
            paths: false,
            tags: vec!["IPTC:Keywords".to_string()],
            common: common.iter().map(|value| (*value).to_string()).collect(),
            held: common.iter().map(|value| (*value).to_string()).collect(),
            read_only: None,
        }
    }

    fn open(library: &Library, common: &[&str], mixed: bool) -> Choice {
        Choice::open(
            field(common, mixed),
            vec![PathBuf::from("/a.jpg")],
            library,
            Options::default(),
        )
    }

    fn node(library: &Library, text: &str) -> usize {
        (0..library.nodes.len())
            .find(|node| library.nodes[*node].text == text)
            .unwrap()
    }

    fn set(values: &[&str]) -> Vec<EditAction> {
        let values = values.iter().map(|value| (*value).to_string()).collect();
        vec![EditAction::Set(FieldValue::List(values))]
    }

    #[test]
    fn a_choice_is_changed_by_the_user_only_and_shows_what_a_change_does() {
        let library = library(LIST);
        // A value that is in no list comes before one that is: the order says nothing.
        let mut choice = open(&library, &["mine", "tree"], false);
        assert!(!choice.changed());
        assert_eq!(choice.held(), ["tree", "mine"]);
        choice.toggle(&library, node(&library, "geyser"));
        choice.untick(&library, "tree");
        assert!(choice.changed());
        assert_eq!(choice.difference(), (vec!["geyser"], vec!["tree"]));
        assert_eq!(choice.newly_ticked(), [node(&library, "geyser")]);
        assert_eq!(choice.actions(&library), set(&["geyser", "mine"]));
        choice.untick(&library, "mine");
        assert_eq!(choice.difference(), (vec!["geyser"], vec!["tree", "mine"]));
        // A category is no keyword, and nothing is ticked for it.
        let before = choice.difference().0.len();
        choice.toggle(&library, node(&library, "places"));
        assert_eq!(choice.difference().0.len(), before);
        choice.reset(&library);
        assert!(!choice.changed());
        assert_eq!(choice.difference(), (vec![], vec![]));
    }

    #[test]
    fn the_tree_is_unfolded_as_the_user_left_it() {
        let library = library(LIST);
        // A short list is open at first; of a long one, the categories at the top are.
        let all = first_unfolded(&library);
        assert_eq!(all.len(), 4, "a synonym is nothing to unfold");
        let mut long = LIST.to_string();
        for n in 0..60 {
            long.push_str(&format!("word{n}\n\tchild{n}\n"));
        }
        let long = Library::build(&[parse("list.txt", long.as_bytes())]);
        assert_eq!(first_unfolded(&long), HashSet::from([node(&long, "places")]));
        // What the photos hold unfolds nothing.
        let mut choice = open(&library, &["La Jolla"], false);
        choice.unfold(&HashSet::from([node(&library, "nature")]));
        let labels: Vec<String> = rows(&library, &choice.chooser, "")
            .into_iter()
            .map(|row| row.label)
            .collect();
        assert_eq!(labels, ["[places]", "nature", "geyser {hot spring}", "tree"]);
        assert!(choice.was_ticked(node(&library, "La Jolla")) && !choice.was_ticked(node(&library, "tree")));
    }

    #[test]
    fn of_photos_that_differ_only_the_difference_is_staged() {
        let library = library(LIST);
        let mut differs = field(&["tree"], true);
        differs.held.push("Wyoming".to_string());
        let mut choice = Choice::open(differs, vec![PathBuf::from("/a.jpg")], &library, Options::default());
        // A keyword that only some of them hold is marked, and stays as it is.
        assert!(choice.some_hold(node(&library, "Wyoming")) && !choice.some_hold(node(&library, "tree")));
        assert_eq!(choice.held_by_some().collect::<Vec<_>>(), ["Wyoming"]);
        // It is ticked for all of them, taken out of those that hold it, and as it was again.
        let wyoming = node(&library, "Wyoming");
        choice.toggle(&library, wyoming);
        let one = |value: &str| vec![value.to_string()];
        assert_eq!(choice.actions(&library), [EditAction::Append(one("Wyoming"))]);
        choice.toggle(&library, wyoming);
        assert!(choice.goes_from_some(wyoming) && choice.changed());
        assert_eq!(choice.difference(), (vec![], vec!["Wyoming"]));
        assert_eq!(choice.actions(&library), [EditAction::Remove(one("Wyoming"))]);
        choice.toggle(&library, wyoming);
        assert!(!choice.changed() && choice.some_hold(wyoming));
        // The same by its chip, together with a keyword of all of them; and it comes back with the
        // ticks when the change is refused.
        choice.untick(&library, "Wyoming");
        choice.untick(&library, "tree");
        let both = vec!["tree".to_string(), "Wyoming".to_string()];
        assert_eq!(choice.actions(&library), [EditAction::Remove(both)]);
        let touched = choice.clone().sent();
        let mut again = field(&["tree"], true);
        again.held.push("Wyoming".to_string());
        let mut again = choice.read_again(again, &library);
        assert_eq!(again.difference().1, ["tree", "Wyoming"]);
        again.touch(&library, &touched);
        assert_eq!(again.difference().1, ["tree", "Wyoming"]);
        choice.reset(&library);
        assert!(!choice.changed());
        choice.toggle(&library, node(&library, "geyser"));
        choice.untick(&library, "tree");
        let list = |value: &str| vec![value.to_string()];
        assert_eq!(
            choice.actions(&library),
            [EditAction::Append(list("geyser")), EditAction::Remove(list("tree"))]
        );
    }

    #[test]
    fn what_is_ticked_stays_when_the_photos_are_read_again() {
        let library = library(LIST);
        let mut choice = open(&library, &["tree"], false);
        choice.chooser.set_expanded(node(&library, "USA"), true);
        choice.toggle(&library, node(&library, "geyser"));
        choice.chooser.extra.push_str("new one;");
        choice.update(&library);
        // Another FastTagger staged "Wyoming" and took "tree" away.
        let now = choice.read_again(field(&["Wyoming"], false), &library);
        assert_eq!(now.difference(), (vec!["geyser", "new one"], vec![]));
        assert_eq!(now.actions(&library), set(&["Wyoming", "geyser", "new one"]));
        assert!(now.chooser.expanded[node(&library, "USA")]);
        // Also when the other one staged a keyword that is in no list: it stays, beside what is typed.
        let mut typed = open(&library, &["mine"], false);
        typed.chooser.extra = "new one".to_string();
        typed.update(&library);
        assert_eq!(typed.difference(), (vec!["new one"], vec!["mine"]));
        let now = typed.read_again(field(&["mine", "theirs"], false), &library);
        assert_eq!(now.difference(), (vec!["new one"], vec!["mine"]));
        assert_eq!(now.actions(&library), set(&["theirs", "new one"]));
        // Nothing changed below it: the text is as it was typed, to the letter.
        typed.chooser.extra = "mine;  half a wo".to_string();
        typed.update(&library);
        let now = typed.read_again(field(&["mine"], false), &library);
        assert_eq!(now.chooser.extra, "mine;  half a wo");
        // An untouched choice is what the photos hold.
        let untouched = open(&library, &["tree"], false).read_again(field(&["geyser"], false), &library);
        assert!(!untouched.changed());
        assert_eq!(untouched.held(), ["geyser"]);
    }

    #[test]
    fn a_change_that_is_on_its_way_is_not_sent_again_and_can_be_taken_back() {
        let library = library(LIST);
        let mut choice = open(&library, &["tree"], true);
        choice.toggle(&library, node(&library, "geyser"));
        let touched = choice.sent();
        assert!(!choice.changed());
        // What is ticked after it is a change of its own.
        choice.toggle(&library, node(&library, "Wyoming"));
        assert_eq!(
            choice.actions(&library),
            [EditAction::Append(vec!["Wyoming".to_string()])]
        );
        // The first one was refused: the photos still hold "tree" alone, and both ticks are there.
        let mut now = choice.read_again(field(&["tree"], true), &library);
        now.touch(&library, &touched);
        assert_eq!(now.difference().0, ["Wyoming", "geyser"]);
    }

    #[test]
    fn a_refused_change_comes_back_by_its_values_on_lists_that_came_while_it_was_on_its_way() {
        let first = library(LIST);
        let mut choice = open(&first, &["tree"], false);
        choice.toggle(&first, node(&first, "geyser"));
        let refused = choice.sent();
        // The new lists come first, and something is ticked on them. Its place in them is not that of
        // the old lists.
        let second = library("water\n\tgeyser\ntree\n");
        let mut choice = choice.on_lists(&second);
        choice.toggle(&second, node(&second, "water"));
        let now = choice.taken_back(field(&["tree"], false), &second, &refused);
        let mut added = now.difference().0;
        added.sort_unstable();
        assert_eq!(added, ["geyser", "water"]);
        let ticked: Vec<&str> = (0..second.nodes.len())
            .filter(|node| now.chooser.checked[*node])
            .map(|node| second.nodes[node].text.as_str())
            .collect();
        assert_eq!(ticked, ["water", "geyser", "tree"]);
    }

    #[test]
    fn ticks_go_over_to_other_lists_by_their_values() {
        let first = library(LIST);
        let mut choice = open(&first, &["tree"], false);
        choice.toggle(&first, node(&first, "geyser"));
        let second = library("water\n\tgeyser\ntree\n");
        let now = choice.on_lists(&second);
        assert!(now.chooser.checked[node(&second, "geyser")]);
        assert_eq!(now.difference(), (vec!["geyser"], vec![]));
        // A keyword that is in no list any more is in the + field.
        let without = library("tree\n");
        let now = choice.on_lists(&without);
        assert_eq!(now.chooser.extra, "geyser;");
        assert_eq!(now.difference(), (vec!["geyser"], vec![]));
        assert!(!open(&first, &["tree"], false).on_lists(&second).changed());
    }

    #[test]
    fn a_search_shows_the_matches_with_what_is_above_and_below_them() {
        let library = library(LIST);
        let mut choice = open(&library, &[], false);
        let labels = |choice: &Choice, search: &str| -> Vec<String> {
            rows(&library, &choice.chooser, search)
                .into_iter()
                .map(|row| row.label)
                .collect()
        };
        assert_eq!(labels(&choice, ""), ["[places]", "nature"]);
        assert_eq!(labels(&choice, "JOLLA"), ["[places]", "USA", "California", "La Jolla"]);
        // A synonym is found too, and a match shows what is below it when it is unfolded.
        assert_eq!(labels(&choice, "hot spring"), ["nature", "geyser {hot spring}"]);
        assert_eq!(labels(&choice, "california"), ["[places]", "USA", "California"]);
        choice.chooser.set_expanded(node(&library, "California"), true);
        assert_eq!(
            labels(&choice, "california"),
            ["[places]", "USA", "California", "La Jolla"]
        );
        assert!(labels(&choice, "nowhere").is_empty());
        // The search unfolded nothing.
        assert_eq!(labels(&choice, ""), ["[places]", "nature"]);
    }

    #[test]
    fn keywords_are_found_again_by_their_path_and_the_latest_come_first() {
        let library = library(LIST);
        let known = paths(&library);
        let geyser = path_of(&library, node(&library, "geyser"));
        assert_eq!(geyser, ["nature", "geyser"]);
        assert_eq!(known.get(&geyser), Some(&node(&library, "geyser")));
        assert_eq!(known.get(&vec!["places".to_string()]), None, "a category is not chosen");
        let one = |name: &str| vec![name.to_string()];
        let mut used = vec![one("a"), one("b"), one("c")];
        remember(&mut used, vec![one("c"), one("d")]);
        assert_eq!(used, [one("c"), one("d"), one("a"), one("b")]);
        remember(&mut used, (0..20).map(|n| one(&n.to_string())).collect());
        assert_eq!(used.len(), USED_LAST);
    }

    #[test]
    fn the_nodes_of_a_path_are_found_with_and_without_its_categories() {
        let library = library(LIST);
        let wyoming = node(&library, "Wyoming");
        assert_eq!(nodes_of(&library, "USA|Wyoming", true), [wyoming]);
        assert_eq!(nodes_of(&library, "places|USA|Wyoming", true), [wyoming]);
        assert!(nodes_of(&library, "Wyoming", true).is_empty());
        assert_eq!(nodes_of(&library, "Wyoming", false), [wyoming]);
    }
}
