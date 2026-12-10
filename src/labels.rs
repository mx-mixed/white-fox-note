use crate::config::{Label, LabelKind};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Presentation {
    pub order: Vec<String>,
    pub hidden: HashMap<String, Hidden>,
    pub trash: HashSet<String>,
    pub show_hidden: bool,
    pub locked: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Hidden {
    Always,
    Today(NaiveDate),
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Page {
    #[default]
    Home,
    Notes,
    Tasks,
    Trash,
}

impl Page {
    pub const ALL: [Self; 4] = [Self::Home, Self::Notes, Self::Tasks, Self::Trash];

    pub fn index(self) -> i32 {
        self as i32
    }
}

impl Presentation {
    pub fn hidden(&self, id: &str, today: NaiveDate) -> bool {
        match self.hidden.get(id) {
            Some(Hidden::Always) => true,
            Some(Hidden::Today(date)) => *date == today,
            None => false,
        }
    }

    pub fn ordered<'a>(&self, labels: &'a [Label]) -> Vec<&'a Label> {
        let mut rows: Vec<_> = labels.iter().collect();
        let positions: HashMap<_, _> = self
            .order
            .iter()
            .enumerate()
            .map(|(i, id)| (id.as_str(), i))
            .collect();
        rows.sort_by_key(|label| {
            positions
                .get(label.id.as_str())
                .copied()
                .unwrap_or(usize::MAX)
        });
        rows
    }

    pub fn contains(&self, page: Page, label: &Label, today: NaiveDate) -> bool {
        if self.trash.contains(&label.id) {
            return page == Page::Trash;
        }
        (self.show_hidden || !self.hidden(&label.id, today))
            && match page {
                Page::Home => true,
                Page::Notes => label.kind == LabelKind::Note,
                Page::Tasks => label.kind == LabelKind::Task,
                Page::Trash => false,
            }
    }

    pub fn reorder(&mut self, all: &[Label], from: &str, to: &str) {
        let mut order: Vec<_> = self
            .ordered(all)
            .iter()
            .map(|label| label.id.clone())
            .collect();
        if let (Some(from), Some(to)) = (
            order.iter().position(|id| id == from),
            order.iter().position(|id| id == to),
        ) {
            let id = order.remove(from);
            order.insert(to, id);
            self.order = order;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use serde_json::json;

    #[test]
    fn sorting_filtering_and_trash_keep_the_underlying_labels() {
        let config: Config = serde_json::from_value(json!({"labels":[
            {"id":"one","title":"One"},
            {"id":"two","title":"Two","type":"note"},
            {"id":"three","title":"Three","type":"note"}
        ]}))
        .unwrap();
        let mut view = Presentation::default();
        view.reorder(&config.labels, "three", "one");
        assert_eq!(
            view.ordered(&config.labels)
                .iter()
                .map(|label| label.id.as_str())
                .collect::<Vec<_>>(),
            ["three", "one", "two"]
        );
        let today = NaiveDate::from_ymd_opt(2026, 12, 10).unwrap();
        let note = config.label("two").unwrap();
        view.hidden.insert(note.id.clone(), Hidden::Today(today));
        assert!(!view.contains(Page::Home, note, today));
        assert!(view.contains(Page::Notes, note, today.succ_opt().unwrap()));
        assert!(!view.contains(Page::Tasks, note, today.succ_opt().unwrap()));
        view.show_hidden = true;
        assert!(view.contains(Page::Home, note, today));
        view.trash.insert(note.id.clone());
        assert!(!view.contains(Page::Home, note, today));
        assert!(view.contains(Page::Trash, note, today));
        view.trash.remove(&note.id);
        assert!(view.contains(Page::Notes, note, today));
    }
}
