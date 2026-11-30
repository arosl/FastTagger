//! What the window remembers from one start to the next: its light or dark look, the field that the keyword
//! panel chooses for, the keywords that were used last, and whether the tables of tags show what
//! values mean. It is no setting of the core: nothing
//! that is staged or written depends on it, and a file that cannot be read is as good as none.

use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Brightness {
    /// As the system has it.
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Look {
    pub brightness: Brightness,
    /// The field of the keyword panel.
    pub field: Option<String>,
    /// The other fields are shown under the keyword panel, with their entry boxes: at first they are,
    /// as in FPT's Metadata for Selected.
    pub other_fields: bool,
    /// The keywords that were used last, each by the names from the top down to it.
    pub used: Vec<Vec<String>>,
    /// View All Metadata and Compare show what values mean ("sRGB"), not what is stored (1).
    pub descriptive: bool,
    /// The boxes of the right panel ([`crate::boxes`]).
    pub boxes: Boxes,
}

/// A box of the right panel: open or closed, and how high it is when open, in points.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Fold {
    pub open: bool,
    pub height: f32,
}

/// The boxes of the right panel: Preview and Information over Keywords, which has the height that is left.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Boxes {
    pub preview: Fold,
    pub information: Fold,
    pub keywords: bool,
}

impl Default for Boxes {
    fn default() -> Boxes {
        Boxes {
            preview: Fold {
                open: true,
                height: 180.0,
            },
            information: Fold {
                open: true,
                height: 180.0,
            },
            keywords: true,
        }
    }
}

impl Default for Look {
    fn default() -> Look {
        Look {
            brightness: Brightness::default(),
            field: None,
            other_fields: true,
            used: Vec::new(),
            descriptive: false,
            boxes: Boxes::default(),
        }
    }
}

const FILE: &str = "window.json";

impl Look {
    /// What was kept in the application data folder, or the look of a new installation.
    pub fn load(folder: &Path) -> Look {
        let mut look: Look = std::fs::read(folder.join(FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        look.used.truncate(crate::choice::USED_LAST);
        look
    }

    /// Keeps the look, if the folder is there. A look that is not kept is not worth a message.
    pub fn save(&self, folder: &Path) {
        // A window that ends while it writes leaves the file as it was.
        let written = folder.join(format!("{FILE}.{}", std::process::id()));
        if let Ok(json) = serde_json::to_vec_pretty(self)
            && std::fs::write(&written, json).is_ok()
        {
            let _ = std::fs::rename(&written, folder.join(FILE));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_look_is_kept_and_a_file_that_is_none_is_the_look_of_a_new_installation() {
        let folder = tempfile::tempdir().unwrap();
        assert_eq!(Look::load(folder.path()), Look::default());
        let look = Look {
            brightness: Brightness::Dark,
            field: Some("keywords".to_string()),
            other_fields: false,
            used: vec![vec!["nature".to_string(), "geyser".to_string()]],
            descriptive: true,
            boxes: Boxes {
                preview: Fold {
                    open: false,
                    height: 300.0,
                },
                ..Boxes::default()
            },
        };
        look.save(folder.path());
        assert_eq!(Look::load(folder.path()), look);
        let names: Vec<_> = std::fs::read_dir(folder.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, [FILE]);
        // Another version's file: what is known of it is used.
        std::fs::write(folder.path().join(FILE), r#"{"brightness":"light","photo":9,"more":1}"#).unwrap();
        let read = Look::load(folder.path());
        assert_eq!(read.brightness, Brightness::Light);
        std::fs::write(folder.path().join(FILE), "not json").unwrap();
        assert_eq!(Look::load(folder.path()), Look::default());
        // Without the folder nothing is kept and nothing fails.
        look.save(&folder.path().join("gone"));
    }
}
