//! The working copy of the Settings page: the fields and settings as the user is editing them,
//! before "Save". The rules of what can be saved are the core's
//! ([`fasttagger_core::engine::check_configuration`]); this module only turns rows of text into
//! the core's types and back.

use fasttagger_core::engine::{KeywordFileSetting, Settings, SlideshowSettings, check_configuration};
use fasttagger_core::keywords::Options;
use fasttagger_core::plan::{FieldDefinition, new_field_id};

/// One row of the fields table.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FieldDraft {
    /// The ID of the saved field that this row edits. A row that was added has none yet.
    pub id: Option<String>,
    pub label: String,
    /// The tags as they are typed: separated by commas.
    pub tags: String,
    pub large: bool,
    /// The label of the field that receives the single keywords, or empty.
    pub flat: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Draft {
    pub fields: Vec<FieldDraft>,
    pub files: Vec<KeywordFileSetting>,
    /// Short word and expansion. A row with nothing in it is not saved.
    pub abbreviations: Vec<(String, String)>,
    pub use_abbreviations: bool,
    pub use_suggestions: bool,
    pub chooser: Options,
    /// The folders that the search index holds.
    pub repositories: Vec<String>,
    pub slideshow: SlideshowSettings,
    /// A write keeps its copy of each original.
    pub keep_originals: bool,
    /// What is saved: `changed` compares with it, and a row that was not edited keeps its origin.
    saved_fields: Vec<FieldDefinition>,
    saved: Settings,
}

impl Draft {
    pub fn new(fields: &[FieldDefinition], settings: &Settings) -> Draft {
        let label_of = |id: &str| {
            fields
                .iter()
                .find(|field| field.id == id)
                .map_or_else(|| id.to_string(), |field| field.label.clone())
        };
        Draft {
            fields: fields
                .iter()
                .map(|field| FieldDraft {
                    id: Some(field.id.clone()),
                    label: field.label.clone(),
                    tags: field.tags.join(", "),
                    large: field.multiline,
                    flat: field.flat_field.as_deref().map(label_of).unwrap_or_default(),
                })
                .collect(),
            files: settings.keyword_files.clone(),
            abbreviations: settings.abbreviations.clone(),
            use_abbreviations: settings.use_abbreviations,
            use_suggestions: settings.use_suggestions,
            chooser: settings.chooser,
            repositories: settings.repositories.clone(),
            slideshow: settings.slideshow.clone(),
            keep_originals: settings.keep_originals,
            saved_fields: fields.to_vec(),
            saved: settings.clone(),
        }
    }

    /// The fields and settings as the page holds them now, in the core's types.
    pub fn configuration(&self) -> (Vec<FieldDefinition>, Settings) {
        // Every row gets its ID first: a new row's ID comes from its label and is no ID that
        // another row has.
        let mut taken: Vec<String> = self.fields.iter().filter_map(|row| row.id.clone()).collect();
        let ids: Vec<String> = self
            .fields
            .iter()
            .map(|row| {
                row.id.clone().unwrap_or_else(|| {
                    let known: Vec<&str> = taken.iter().map(String::as_str).collect();
                    let free = new_field_id(&row.label, &known);
                    taken.push(free.clone());
                    free
                })
            })
            .collect();
        let same = |a: &str, b: &str| a.trim().to_lowercase() == b.trim().to_lowercase();
        let fields = self
            .fields
            .iter()
            .zip(&ids)
            .map(|(row, id)| {
                let saved = self.saved_fields.iter().find(|field| field.id == *id);
                let flat = row.flat.trim();
                let definition = FieldDefinition {
                    id: id.clone(),
                    label: row.label.trim().to_string(),
                    tags: row
                        .tags
                        .split(',')
                        .map(str::trim)
                        .filter(|tag| !tag.is_empty())
                        .map(str::to_string)
                        .collect(),
                    multiline: row.large,
                    legacy_size: saved.and_then(|field| field.legacy_size.clone()),
                    legacy_db: saved.and_then(|field| field.legacy_db),
                    // A label that no field has is passed on as it is: the core then says so.
                    flat_field: (!flat.is_empty()).then(|| {
                        self.fields
                            .iter()
                            .zip(&ids)
                            .find(|(other, _)| same(&other.label, flat))
                            .map_or_else(|| flat.to_string(), |(_, id)| id.clone())
                    }),
                    provenance: "user".to_string(),
                };
                match saved {
                    // A row that was not edited is the field it was, with its origin.
                    Some(saved)
                        if (FieldDefinition {
                            provenance: saved.provenance.clone(),
                            ..definition.clone()
                        }) == *saved =>
                    {
                        saved.clone()
                    }
                    _ => definition,
                }
            })
            .collect();
        let settings = Settings {
            keyword_files: self.files.clone(),
            abbreviations: self
                .abbreviations
                .iter()
                .map(|(short, long)| (short.trim().to_string(), long.clone()))
                .filter(|(short, long)| !short.is_empty() || !long.trim().is_empty())
                .collect(),
            use_abbreviations: self.use_abbreviations,
            use_suggestions: self.use_suggestions,
            chooser: self.chooser,
            repositories: self.repositories.clone(),
            slideshow: self.slideshow.clone(),
            keep_originals: self.keep_originals,
        };
        (fields, settings)
    }

    /// Something on the page differs from what is saved.
    pub fn changed(&self) -> bool {
        let (fields, settings) = self.configuration();
        fields != self.saved_fields || settings != self.saved
    }

    /// Why the settings cannot be saved as they are, or `None`.
    pub fn refusal(&self) -> Option<String> {
        let (fields, settings) = self.configuration();
        check_configuration(&fields, &settings).err().map(|e| e.message)
    }

    /// What the page says under each field row: why the field would be read-only, or nothing.
    pub fn field_notes(&self) -> Vec<String> {
        let (fields, _) = self.configuration();
        fields
            .iter()
            .map(|field| match field.writable() {
                Err(refusal) if !field.label.is_empty() || !field.tags.is_empty() => refusal.message,
                _ => String::new(),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fasttagger_core::plan::default_fields;

    #[test]
    fn a_draft_of_what_is_saved_is_unchanged_and_gives_it_back() {
        let fields = default_fields();
        let settings = Settings {
            keyword_files: vec![KeywordFileSetting {
                path: "/lists/nature.txt".to_string(),
                active: true,
            }],
            abbreviations: vec![("yst".to_string(), "Yellowstone;".to_string())],
            use_abbreviations: true,
            use_suggestions: false,
            chooser: Options {
                parents: true,
                categories: false,
                synonyms: true,
            },
            repositories: vec![std::env::temp_dir().join("photos").to_string_lossy().into_owned()],
            slideshow: SlideshowSettings {
                caption_fields: vec!["title".to_string(), "city".to_string()],
                caption_place: fasttagger_core::engine::CaptionPlace::Right,
                seconds: 7,
                ..SlideshowSettings::default()
            },
            keep_originals: false,
        };
        let draft = Draft::new(&fields, &settings);
        assert!(!draft.changed());
        assert_eq!(draft.configuration(), (fields.clone(), settings));
        assert_eq!(draft.refusal(), None);
        // The hierarchical field names its flat field by label.
        assert_eq!(draft.fields[3].flat, "Keywords");
        assert_eq!(draft.fields[2].tags, "MWG:Keywords");
        assert!(draft.field_notes().iter().all(String::is_empty));
    }

    #[test]
    fn edited_rows_become_user_fields_and_new_rows_get_ids_of_their_own() {
        let fields = default_fields();
        let mut draft = Draft::new(&fields, &Settings::default());
        // A renamed field keeps its ID; the field that names it by label follows the rename.
        draft.fields[2].label = "Tags".to_string();
        draft.fields[3].flat = " tags ".to_string();
        draft.fields.push(FieldDraft {
            label: "Title".to_string(),
            tags: "IPTC:ObjectName ,XMP-dc:Title,, ".to_string(),
            ..FieldDraft::default()
        });
        draft.fields.push(FieldDraft {
            label: "Écrit par!".to_string(),
            tags: "IPTC:By-line".to_string(),
            ..FieldDraft::default()
        });
        draft.abbreviations.push((String::new(), "  ".to_string()));
        draft
            .abbreviations
            .push((" np ".to_string(), "National Park".to_string()));
        assert!(draft.changed());
        let (saved, settings) = draft.configuration();
        assert_eq!((saved[2].id.as_str(), saved[2].label.as_str()), ("keywords", "Tags"));
        assert_eq!(saved[2].provenance, "user");
        assert_eq!(saved[3].flat_field.as_deref(), Some("keywords"));
        assert_eq!(saved[3].provenance, "default", "this field is as it was");
        assert_eq!(saved[0], fields[0]);
        // "title" is taken by the first field.
        assert_eq!(saved[8].id, "title-2");
        assert_eq!(saved[8].tags, ["IPTC:ObjectName", "XMP-dc:Title"]);
        assert_eq!(saved[9].id, "écrit-par");
        assert_eq!(
            settings.abbreviations,
            [("np".to_string(), "National Park".to_string())]
        );
        // Two fields with one label cannot be saved, and the page says so.
        assert_eq!(draft.refusal().as_deref(), Some("Two fields have the label Title."));
        draft.fields[8].label = "Object name".to_string();
        assert_eq!(draft.refusal(), None);
    }

    #[test]
    fn what_cannot_be_written_or_saved_is_said_per_row() {
        let mut draft = Draft::new(&default_fields(), &Settings::default());
        draft.fields[0].tags = "Title".to_string();
        draft.fields[1].tags = "XMP-dc:Description, IPTC:Keywords".to_string();
        draft.fields[4].tags = String::new();
        draft.fields.push(FieldDraft::default());
        let notes = draft.field_notes();
        assert!(notes[0].contains("names no group"), "{}", notes[0]);
        assert!(notes[1].contains("mixes list tags and text tags"), "{}", notes[1]);
        assert!(notes[4].contains("has no tag"), "{}", notes[4]);
        assert_eq!(notes[2], "");
        assert_eq!(notes[8], "", "an empty new row says nothing yet");
        // An unknown tag is saved, read-only; an empty label or a missing flat field is not.
        assert_eq!(draft.refusal().as_deref(), Some("Field 9 has no label."));
        draft.fields.pop();
        assert_eq!(draft.refusal(), None);
        draft.fields[3].flat = "Nowhere".to_string();
        assert_eq!(
            draft.refusal().as_deref(),
            Some(
                "The field Hierarchical Keywords names \"Nowhere\" as its flat list field, and there is no such field."
            )
        );
        draft.fields[3].flat = "Title".to_string();
        draft.fields[0].tags = "XMP-dc:Title".to_string();
        assert!(
            draft
                .refusal()
                .unwrap()
                .contains("the field Title does not hold a list")
        );
        draft.fields[3].flat = "Hierarchical Keywords".to_string();
        assert!(draft.refusal().unwrap().contains("names itself"));
    }
}
