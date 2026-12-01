# Screenshots

The screenshots show the real FastTagger window, with generated photos and invented keywords. They
never show a real photo. The repository holds no image files: `.gitignore` blocks them. This file
names the screenshots and tells how to make them.

## The showcase

The one exception (30 November 2026; SPEC.md §17.8): the pictures in [`showcase/`](showcase/) show
the real window with eight photos of whale sharks that their author published for this purpose. They
are illustrations of the application, not test fixtures, and no test reads them. They are added or
replaced only by that decision, never by a test or a script. The window is 1380 by 900, without a display
(`--headless`, the window's MCP server), on copies of the photos; the keywords Mexico, Isla Mujeres,
Diving, GoPro12 and Whaleshark come from a small keyword list of places, activities, cameras and animals.

| Picture | What it shows |
|---|---|
| [`browse-dark.png`](showcase/browse-dark.png), [`browse-light.png`](showcase/browse-light.png) | A folder of eight photos, one selected: the Preview, the keywords of the photo as chips, and the keyword list with its ticks. |
| [`context-menu-dark.png`](showcase/context-menu-dark.png), [`context-menu-light.png`](showcase/context-menu-light.png) | The context menu of a photo. |
| [`ticked-dark.png`](showcase/ticked-dark.png) | All eight selected, Whaleshark ticked in the list and not staged yet: "new", Change and Cancel. |
| [`staged-dark.png`](showcase/staged-dark.png) | After Change: the pencils, "8 pending changes", "staged, not written". |
| [`pending-dark.png`](showcase/pending-dark.png) | Pending Changes: the keywords that each photo will hold. |
| [`written-dark.png`](showcase/written-dark.png) | After "Write Changed Metadata": the checks and "8 photos written." |
| [`larger-beside-dark.png`](showcase/larger-beside-dark.png), [`larger-beside-light.png`](showcase/larger-beside-light.png) | The larger view next to the keyword panel. |
| [`menu-dark.png`](showcase/menu-dark.png) | The menu. |

## Make the screenshots

1. Build the test version of the window: `cargo build -p fasttagger --features ui-test`. This
   version has an MCP server that a script or an agent uses to operate the window. No release has
   this server.
2. Make a folder of generated photos. Use shapes and colours, never a real photo.
3. Start a virtual X server (Xvfb) with the size 1380 by 900. Mesa's software OpenGL draws the
   window there.
4. Start the window with `--photo-root DIR` (the folder of the photos) and `--data-dir DIR` (a
   folder in it). Set `FASTTAGGER_WINDOW_MCP_PORT` to operate the window through its MCP server.
5. Take each picture with `import -window <id> <file>` (ImageMagick).

To select the light or the dark look, use **Appearance** in the menu. You can also write
`{"brightness":"dark"}` into `window.json` in the data folder before the start.

Some tests save their own pictures when `FASTTAGGER_SCREENSHOT_DIR` names a folder:
`crates/fasttagger/tests/window_mcp.rs` (the fields, the Preview box, the Command Builder) and
`crates/fasttagger/tests/window/slideshow.rs` (a slide that the export wrote).

The pictures are not the same byte for byte each time. No test compares them. The tests of
`crates/fasttagger/tests/window.rs` and `crates/fasttagger/tests/window/` check what the screens
show.

## The pictures

Each name has a `-light.png` and a `-dark.png`.

| Name | What it shows |
|---|---|
| `start` | No folder is open: where to start, and the recent folders. |
| `browse` | A folder of 104 photos, one selected: the photos, and the keyword panel with its tree. |
| `ticked` | Five photos selected, two keywords ticked and not staged: "new" in the tree, the chips, Change and Cancel. |
| `staged` | The same after Change: the amber pencils, "staged, not written", the pending changes, the keywords used last. |
| `search` | A search in the keyword lists: the matches, with the keywords above them. |
| `differ` | Photos that are different: the keywords that only some of them have. |
| `pending` | Pending Changes: the staged edits, the check of the photos, one change with the photo before and after. |
| `written` | After "Write Changed Metadata": the green checks and the result line. |
| `larger` | The larger photo view, fitted to the window. |
| `larger-full` | The same photo at 100 %. |
| `larger-zoomed` | The same photo, zoomed with the wheel. |
| `larger-beside` | Ctrl-O: the larger view next to the keyword panel, two keywords ticked for the photo. |
| `larger-beside-next` | The same after Ctrl-S, Esc and the Right arrow: the next photo is shown and selected, and the keywords used last are shown. |
| `larger-whole` | After a double click: the photo fills the window. |
| `results` | Result per photo. |
| `restore-batch` | The question before FastTagger restores a batch. |
| `recovery` | The Recovery view at the start, after a write was stopped. |
| `settings-fields` | Settings: the fields of a new installation. |
| `settings-changed` | The same, with a tag that FastTagger cannot write: its row tells this, "not saved", "Back without saving". |
| `settings-lists` | Settings: two keyword list files. One has a line that you cannot select. The boxes that the keyword panel starts with. |
| `settings-abbreviations` | Settings: the abbreviations. |
| `settings-folders` | Settings: two search folders. |
| `settings-slideshow` | Settings: the slideshow tab, the caption fields ticked, not saved. |
| `import-start` | Import Settings before you select an export. |
| `import` | The contents of an export: the keyword list files, the fields with their labels, the abbreviations, and what FastTagger cannot use. |
| `import-changes` | The changes of the import, before "Confirm and apply". |
| `import-report` | After the import: the FastPhotoTagger settings next to the FastTagger settings, and the import report. |
| `search-metadata` | Search Metadata: the index, a saved search, a row with a word, the photos found. |
| `search-terms` | Search Metadata with two terms. |
| `search-results` | The photos found, in the place of the folder. The panel names the folder of the photo. |
| `all-metadata` | View All Metadata: the lines of a photo. One line is selected, and its full value is below. |
| `retained` | Retained Originals: a folder with its batch, and copies without a record. |
| `retained-question` | The question before FastTagger removes originals. |
| `about` | About: the version, the licences, the facts, and a self-test that passed. |
| `menu` | The menu. |
| `keys` | The list of shortcuts (F1). |
| `fast-tagger` | The Fast Tagger at the first photo. |
| `fast-tagger-typed` | At the next photo after Enter: one change is pending, and an entry is typed. |
| `fast-tagger-refused` | An entry that FastTagger refused, with the reason. |
| `several-folders` | The page "Several Folders" with three folders selected. |
| `merged` | The photos of three folders, merged and sorted by name. |
| `groups` | The same in groups: each group starts with the icon and the name of its folder. |
| `sort-menu` | The button "Sort: Name" in the top bar, open: Name, Date taken, Date changed, the direction, More…. |
| `arrange` | Sort and Thumbnails: by Keywords with a promoted term, then by Title; the labels Title and Keywords ticked; the size. |
| `arrange-dates` | Sort and Thumbnails at Date taken, descending: Promote is off, the label Date taken is ticked. |
| `sorted-groups` | The photos in that order, in groups, with the labels below them. |
| `sorted-labels` | The same, merged, at the selected photo. |
| `sorted-dates` | The photos by date taken, newest first, with the date below each photo. Photos without a date are last. |
| `inspect` | Inspect Metadata: staged cells, two changed cells, a search, the words. |
| `inspect-typed` | The same, with text typed into a cell. |
| `compare` | Compare Metadata with four photos: the fields and the tags, and what is different. |
| `compare-copied` | The same with both filters, and the keywords of one photo copied to another. |
| `multitagger` | The MultiTagger next to the photos, with four lists and three boxes ticked for one photo. A slanted keyword: only this photo has it. One list is of a field that has no keywords. |
| `multitagger-edit` | Three photos: half-ticked boxes, `+++`, the line that edits a value, a new value typed below the name of a list. |
| `multitagger-question` | The question before you leave changed lists. |
| `photo-menu` | The menu of a right click on one of three selected photos, with its keys and the hint of "Show in folder". |
| `keywords-pasted` | The keywords of one photo copied and pasted on three photos: staged, not written, and the status line. |
| `boxes` | The right panel: Preview, Information and Keywords, for a photo from a camera (date taken with the time zone, camera, lens, exposure, position, title, keywords). |
| `boxes-several` | Three photos selected: the preview and the information show the photo that the keyboard is on. The preview tells how many photos are selected. |
| `boxes-pending` | A keyword staged for the photo: the Keywords line shows "pending", with the keywords of the file below it. |
| `boxes-keywords-closed` | The keyword box closed: the information box gets the height. |
| `boxes-closed` | Preview and Information closed: the keyword box gets the panel. |
| `rename` | Rename, the first of three photos: the new name typed, and the extension that stays. |
| `move-to` | Move to: the folder typed, "Choose…", and the files that move with the photos. |
| `move-result` | The result of the move, photo by photo. |
| `delete` | The question before three photos go into the trash, with their names. |
| `slideshow`, `slideshow-next` | The slideshow on a slide, with its buttons at the bottom. |

## Screens without a picture

- A photo that FastTagger cannot edit, a conflict, a notice, and the other menus. Tests check them.
- The Command Builder. The test `an_agent_renames_photos_by_their_date_taken_and_checks_them` in
  `crates/fasttagger/tests/window_mcp.rs` takes pictures of three of its forms in the dark look
  when `FASTTAGGER_SCREENSHOT_DIR` names a folder.
