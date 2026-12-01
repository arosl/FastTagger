# Screenshots

The screenshots of the tests show the real FastTagger window, with generated photos and invented
keywords. They never show a real photo, and the repository does not keep them: `.gitignore` blocks
image files. The one exception is the showcase below. This file shows the showcase, names the
screenshots of the tests and tells how to make them.

## The showcase

The pictures in [`showcase/`](showcase/) show the real window with eight photos of whale sharks. The
author of the photos published them for this purpose. The pictures are illustrations of the
application. They are not test fixtures, and no test reads them. They are the only image files in the
repository (SPEC.md §17.8). A script or a test never adds or replaces them.

The window is 1380 by 900. It ran without a display (`--headless`, with the window's MCP server), on
copies of the photos. The keywords Mexico, Isla Mujeres, Diving, GoPro12 and Whaleshark come from a
small keyword list of places, activities, cameras and animals.

### Browse a folder

A folder of eight photos, with one photo selected. On the right: the preview, the keywords of the
photo, and the keyword lists with their ticks. The dark look and the light look:

| Dark | Light |
|---|---|
| ![A folder of eight photos in the dark look, with the preview and the keyword lists of the selected photo](showcase/browse-dark.png) | ![The same folder in the light look](showcase/browse-light.png) |

### Tick a keyword

All eight photos are selected, and Whaleshark is ticked in the list. The keyword is not staged yet:
the list shows "new", and Change and Cancel are below the panel.

![Eight selected photos, with the keyword Whaleshark ticked and marked new, and the buttons Change and Cancel](showcase/ticked-dark.png)

### Stage the change

After Change, each photo shows an amber pencil. The button at the top shows "8 pending changes", and
the panel shows "staged, not written". The photos do not change yet.

![Eight photos with an amber pencil each, and the button 8 pending changes at the top](showcase/staged-dark.png)

Click the amber button to see the pending changes: the keywords that each photo will have after the
write.

![The list of pending changes: one line for each photo, with its keywords and "will be written"](showcase/pending-dark.png)

### Write the changes

After **Write Changed Metadata**, each written photo shows a green check, and the status line shows
"8 photos written."

![Eight photos with a green check each, and the line 8 photos written](showcase/written-dark.png)

### The menu of a photo

A right click on a photo opens its menu: turn, larger view, metadata, show in folder, copy, rename,
move and delete.

| Dark | Light |
|---|---|
| ![The menu of a photo in the dark look, with the commands and their keys](showcase/context-menu-dark.png) | ![The same menu in the light look](showcase/context-menu-light.png) |

### The larger view

The larger view of one photo, next to the keyword panel. Use it to see the photo and change its
keywords at the same time.

| Dark | Light |
|---|---|
| ![One photo shown large in the dark look, with its keywords and the keyword lists beside it](showcase/larger-beside-dark.png) | ![The same view in the light look](showcase/larger-beside-light.png) |

### The menu

The menu at the top right has the other screens, the restore commands and the appearance.

![The open menu, with the screens, the restore commands and the choice of the light or the dark look](showcase/menu-dark.png)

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

## The pictures of the tests

Each name has a `-light.png` and a `-dark.png`. The repository does not keep these pictures.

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
