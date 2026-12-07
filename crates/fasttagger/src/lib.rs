//! FastTagger, the application: the egui window and the glue that calls `fasttagger-core`
//! directly (SPEC.md §1.5, §13). The binary in `main.rs` only parses the command line.

pub mod about_page;
pub mod agent;
pub mod app;
pub mod arrange;
pub mod boxes;
pub mod choice;
pub mod cli;
pub mod command_page;
pub mod desktop;
pub mod ends;
pub mod fast_tagger;
pub mod fields;
pub mod filing;
pub mod grid;
#[cfg(any(test, feature = "ui-test"))]
pub mod headless;
pub mod importing;
pub mod keys;
pub mod look;
pub mod mcp;
#[cfg(any(test, feature = "ui-test"))]
pub mod mcp_http;
pub mod menu_bar;
pub mod metadata_page;
pub mod multi_panel;
pub mod pages;
pub mod panel;
pub mod photo;
pub mod raster;
pub mod retained_page;
pub mod reveal;
pub mod search;
pub mod search_page;
pub mod settings;
pub mod settings_page;
pub mod several;
pub mod slideshow;
pub mod suggest_list;
pub mod table_page;
pub mod tables;
pub mod text;
pub mod theme;
#[cfg(any(test, feature = "ui-test"))]
pub mod ui_test;
pub mod view;
#[cfg(feature = "ui-test")]
pub mod window_mcp;
pub mod worker;
pub mod zoom;
