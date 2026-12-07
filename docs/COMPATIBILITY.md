# FastTagger and FastPhotoTagger

This page is for users who know FastPhotoTagger and for persons who check what FastTagger does. It
tells:

- what FastTagger does the same as FastPhotoTagger,
- where FastTagger is different on purpose, and why,
- what FastTagger writes into a photo, what it keeps and what it refuses,
- the known limitations.

FastTagger was inspired by FastPhotoTagger. It is a separate project, with no affiliation with
FastPhotoTagger. The comparison on this page is with FastPhotoTagger 4.3.

## How the comparison was made

FastTagger copies the behaviour of FastPhotoTagger that a user can see. Its sources are the public
documentation of FastPhotoTagger (the user guide, the page on hierarchical keywords, the revision
history) and runs of FastPhotoTagger 4.3. Nobody read the source code of FastPhotoTagger or of
ExifTool.

- **Writes.** FastPhotoTagger 4.3 made 165 recorded writes on test photos. The tests make each of
  these writes in FastTagger, on a copy of the same photo. Then they compare each tag with the photo
  that FastPhotoTagger wrote. Each difference must agree with a named rule. The rules are the
  differences on this page.
- **Keyword lists.** The tests read 69 keyword choices that were recorded in FastPhotoTagger 4.3:
  the tree that it showed, the clicks, and what it wrote.
- **Searches.** FastPhotoTagger 4.3 made 315 searches over 93 generated photos. FastTagger makes
  the same searches and finds the same photos, except for 7 searches. The differences are in
  "Search" below.
- **ExifTool as a reference.** The tests compare FastTagger with a fixed version of ExifTool
  (13.64). FastPhotoTagger uses ExifTool to write photos, so ExifTool shows what such a write does.
  FastTagger does not contain ExifTool and does not start it.

Where FastPhotoTagger was not run for a behaviour, FastTagger follows the documentation. If the
documentation does not tell, FastTagger does the safest thing that agrees with it.

## What works the same

- **Keyword lists.** A keyword list is a text file with one keyword on each line. One space or one
  tab of indent makes a child. `{text}` is a synonym and `[text]` is a category. A spreadsheet saved
  as CSV with tabs is a keyword list too. Several files can be active.
- **The keyword chooser** shows the keywords in the order of the files. "Include Parent Keywords",
  "Include Parent [Categories]" and "Include {Synonyms}" work as in FastPhotoTagger.
- **Fields.** A field has a label and one or more tags. A list field separates its items with
  semicolons. When the selected photos differ, the field shows `***multiple_values***`.
- **Entries.** A typed value replaces the field. `+++value` appends to the value of each photo.
  `---value` removes the value from each photo. A line break becomes a space.
- **The button of a field** shows when you type into the field. It reads "Change", or "Append" for
  `+++` and "Remove" for `---`.
- **Abbreviations** are expanded when you stage the value. An abbreviation must have white space on
  each side.
- **Change and Ctrl-S** stage the edit. They do not write the photo. **Write Changed Metadata**
  writes the photos.
- **The Fast Tagger** (Ctrl-T) shows one photo with one entry. Enter stages the entry and goes to
  the next photo.
- **Keywords** go to XMP and to IPTC. A JPEG without IPTC gets an IPTC block when you write
  keywords.
- **The modification time** of a written photo is the time of the write.
- **No `_original` file** is left next to the photo.
- **Settings files.** "Import Settings…" reads the file of FastPhotoTagger's "Export Settings".
  "Export Settings…" writes the same format.
- **Search** uses the search words of FastPhotoTagger.
- **The Command Builder** has the commands of FastPhotoTagger that users use, as forms.

## Where FastTagger is different on purpose

Each row tells what FastTagger does, what FastPhotoTagger 4.3 does, and why FastTagger is
different. The main reasons are these:

- FastTagger does not lose data without a word.
- An edit changes only what the user changes.
- A photo is never written in place, so it is always one complete version.

### Keyword lists

| FastTagger | FastPhotoTagger | Why |
|---|---|---|
| A line with too much indent is read as one level deeper, with a note that tells the file and the line. The rest of the list is read. | Shows an error, and then a chooser without the rest of that list. | You do not lose the rest of the list. |
| Skips a byte-order mark. Reads UTF-16 and Windows-1252 files. | Keeps the mark in the first keyword. Writes U+FFFD for text that is not UTF-8. | The keyword stays as you wrote it. |
| A no-break space at the end of a line is white space. | Keeps it in the keyword. | You cannot see the space. |
| The same path two times in the lists is one entry, with a note. | Shows two entries. An untouched "Change" can lose a path of the photo. | No data loss. |
| A synonym in an incorrect place, and a name with `\|`, `;` or a control character, is an error with its place. | Uses the first without a word, and splits the name. | No value that you did not see. |
| A double quotation mark in a keyword list is part of the name. | Removes it. | A name is never changed without a word. |
| A category has no box in the chooser. | A ticked category is written as a keyword. | A category is not a keyword. |
| An incorrect list leaves the last correct list in use, for display only. | Shows an error, and what it read before the error. | Staged edits stay correct. |

### The keyword panel

| FastTagger | FastPhotoTagger | Why |
|---|---|---|
| The keyword panel is always open. What you tick is staged when you select other photos, without Change. | The chooser opens with a right click. It stays open until Change or Cancel. | Tagging is the main task. Ticks are never lost. |
| A keyword that only some of the selected photos have shows a dash. You can give it to all photos or remove it. | No mark. | You can see the state of each keyword. |
| The paths with a synonym come directly after each path that holds its keyword. | Writes them after the whole branch of the keyword. | Each path is next to its synonyms. |
| The chooser ticks only the keywords that the field holds. Values that are in no list, or that are a synonym, show in the `+` field. | Also ticks their parents, and Change then writes them. | Change does not add values. |
| The chooser changes only what you tick or untick. | Writes the whole field again, also when you touch nothing. It can drop values. | An edit changes only what you change. |
| The existing values keep their order. New values go after them. | Puts all values in the order of the list. | The order of a list is kept. |
| A change of the hierarchical field changes the flat field by the paths that you add and remove, photo by photo. A keyword leaves the flat field only when no remaining path holds it. Flat keywords that come from no path stay. | Replaces the flat field. Flat keywords that come from no path are lost. `---` also removes keywords that another path holds. | No data loss. |
| A suggestion that you take also replaces the words before it, if it starts with them. | Leaves `green green apple;` for `green ap`. | The entry shows what you meant. |
| Suggestions are in a file of FastTagger, which it only adds to. "Import Settings…" can import FastPhotoTagger's `autokeywords.txt`. | Writes its file again, in a new order. | Your file is not changed. |
| Paths are suggested only for hierarchical fields. A line that would be another keyword when you type it is not suggested. | Suggests all. | A flat field takes no path. |

### Fields

| FastTagger | FastPhotoTagger | Why |
|---|---|---|
| A field can be written only when each of its tags is one of 18 verified tags, or `MWG:Keywords`. `XMP-xmp:Rating` takes only -1 to 5, without `+++` and `---`. Other fields are read-only. | Writes each tag that ExifTool writes. | A tag is written only when FastTagger knows where it goes. |
| A tag without a group makes its field read-only. | Writes it. | The places of such a tag are not known before the write. |
| A field that has a list tag and a text tag is read-only. | Writes both. | One entry cannot be a list and a text. |
| For XMP Title, Description and Rights, FastTagger writes the default language and keeps the other languages. | ExifTool removes the other languages. | No data loss. |
| With several tags in a field, `+++` and `---` work on the list of each tag. A replace writes the same list to all tags. | Writes only the typed items to the other tags, or deletes them. | Each other value is kept. |
| A value that is too long for an IPTC tag is refused when you stage it. The message gives the limit. A keyword can have 64 bytes, a caption 2,000 bytes. | Writes the value, longer than the IPTC standard allows, without a warning. | No data loss without a word. |
| A new installation has the fields of FastTagger. | Has six default fields, with IPTC tags for Caption and Keywords. | The default fields of FastTagger are fields that it can write. |
| The Fast Tagger edits the fields that hold keywords. | Also has the other fields. | The window edits keywords. Other fields have their own entry boxes. |

### Pending changes and writes

| FastTagger | FastPhotoTagger | Why |
|---|---|---|
| Pending Changes has one row for each staged edit of a field. The row details show the tags that the write changes. | One row for each tag. | You can see each edit and its tags. |
| An edit whose write fails or is refused stays in Pending Changes, with the reason. | Removes the row after the write, also when the write failed. | You can try again. |
| A photo without write permission is listed with the other photos. A write of it is refused, with the reason. | Does not list it. | You can see that the photo is locked. |
| The photo is replaced by a new file. It gets a new inode, and on Linux a new creation time. | Writes the photo in place. | The photo is always one complete version. |
| An edit of XMP only, on a photo without IPTC, makes no IPTC block. | Makes an empty IPTC block. | The block holds nothing. |
| An edit of XMP only keeps the IPTC block and its digest as they are. | Changes the block on each write and makes its digest incorrect. | The block is not part of the edit. |
| An edit that changes nothing is not written. | Writes it. | The photo stays the same. |
| A photo with an XMP sidecar is read-only. | Writes the photo and ignores the sidecar. | The sidecar and the photo would not agree. |
| An existing XMP packet keeps its toolkit note. | ExifTool writes its own note. | Each other byte of the packet stays. |
| An IPTC block that the edit makes empty is removed. | Keeps an empty block. | The block holds nothing. |
| With several IPTC digests, a keyword edit updates each digest where it is. | Can leave an incorrect digest. | Other programs read the correct keywords. |
| IPTC text in a coding that is not UTF-8 stays as it is. An edit that would write a guess is refused. | Declares the block UTF-8. The old text can then not be read correctly. | No text is lost. See "IPTC text in another coding". |
| Data after the end of the image, and segments of an unknown kind, are kept. The review tells before the write what the write can make incorrect. | Writes the photo without a check. | You know the risk before the write. See "Data after the end of the image". |
| Every write makes and checks a copy of the original before it replaces the photo. With the setting "Keep a copy of each original after a write" (off by default), the copy stays, and "Restore last write" and "Restore batch…" restore it. | Keeps no original. | A write that fails or stops leaves the photo as it was. With the setting on, you can undo a write. |

### The window

| FastTagger | FastPhotoTagger | Why |
|---|---|---|
| The larger photo view (double click or Ctrl-O) fills the window. Its arrow keys do not change the selection. | Ctrl-O keeps the metadata panel next to the photo. | The panel would edit a different photo than the one in view. |
| View All Metadata shows EXIF, IPTC and XMP as they are stored. It names other structures (maker notes, colour profiles, the MPF index, Photoshop resources) with their size, but does not decode them. | Shows what ExifTool decodes and calculates. | FastTagger shows only what it reads itself. |
| Dates and numbers of XMP show as stored (`2024-01-02T03:04:05+01:00`, `1/250`). | Shows the ExifTool form. | The value is the value of the file. |
| "Descriptive values" on View All Metadata and Compare shows the meaning of a coded value ("sRGB" for an EXIF ColorSpace of 1), next to the stored value. | Shows each value in the ExifTool form. | You see the meaning and the stored value. |
| A field with a tag that FastTagger does not read (a composite tag, a maker-note tag) shows "(FastTagger does not read this tag)". | Shows the value. | No value that FastTagger cannot verify. |
| Inspect and Compare show, search and sort all fields, but change only keyword fields. | Can change all fields. | The window edits keywords. |
| In Compare, the rows of the fields can be edited and show pending changes. The rows of the tags show the files and cannot be edited. | | An edit of a tag could hide a pending change. |
| A changed cell is staged only if the photo still holds what the cell showed. | | No edit replaces another edit without a word. |
| The recent folders show full paths. A folder that is gone stays in the list. No folder opens at the start. | | Two folders can have the same name. A network drive does not make the start slow. |
| The folder buttons sort numbers in names by their value and do not follow links. | | The photos have the same order. A scan does not follow links. |
| Several folders are ticked in a tree of folders, which one button opens. The tree starts at the places of the system and goes to the open folder. The dialog of Open Image Folder also selects several folders. Subfolders are not added. A box above the photos groups them. | Shows a tree of all folders from the root, after a setting. A right-click menu groups them. | The places that you know are at the top. No setting is necessary. |
| Thumbnails start at 192 pixels, and the photos fill each row. | Starts at 160 pixels. | Four large photos fit next to the panel. |
| Numbers in values are sorted as numbers. A photo without a value comes first. | Sorts 10 before 9. | The order is the expected order. |
| Promoted photos are at the top in both directions. | Puts them at the end when the order is descending. | The guide of FastPhotoTagger says "to the top". |
| You can sort by the date taken and by the date of the file. The button "Sort: Name" above the photos changes the order. | Sorts by name or by a field only, in a dialog. | Users asked for a sort by date. |
| The photo menu can show a photo in its folder, open it with the default program, copy paths, and copy and paste keywords. Pasted keywords are staged, as `+++`. | | Users asked for it. |
| The right panel has a Preview box and an Information box above the keyword panel. | | Users asked for it. |
| F1 lists all keys. A key with modifiers works only with exactly those modifiers. | | Ctrl-Shift-O must not also be Ctrl-O. |
| A file whose name starts with `._` is never a photo. | | macOS keeps file attributes in such files on exFAT, FAT and many network shares. They are not pictures. |
| The command line of ExifTool is not available. Saved ExifTool commands of FastPhotoTagger are detected and are not used. | Has an ExifTool command line. | The commands that users use are forms in the Command Builder. |

### Search

| FastTagger | FastPhotoTagger | Why |
|---|---|---|
| The search index belongs to FastTagger. Several FastTagger windows can use it at the same time. You can delete it and make it again. | Its database is open to one program. | The index holds only copies of what the photos hold. |
| All fields of the settings are searched. | Searches the fields with a ticked "DB" box. | Users asked for it. |
| A line break in a value is searched as a line break. | ExifTool changes it to a full stop. | The value is the value of the file. |
| `{…}` compares all letters without case. | Does this for A to Z only. | Names with accents are found. |
| `[ ]` is an error. `[tree:sub]` works for a tree with no other entry and for a tree that is not at the top of the lists. | Finds nothing for the first, and refuses the others. | |
| You can type the count of keywords (`count>=3`) into a row. | Has it in the menu of the old search only. | |
| Recent and saved searches are kept by FastTagger. It reads the search files of FastPhotoTagger. | | Its files are only imported. |
| A value that FastTagger cannot read is unknown. The photo is not in the result, and the result tells how many photos are not. | | Unknown is not the same as missing. |
| The Metadata Explorer shows the values in a list with a column of photo counts. It counts the photos with a value that it cannot read separately. | Shows `Paris#0251`. | A column is easier to read and sort. |
| "Export CSV…" asks where to save the file. | Writes it into the folder of its database. | You choose the place. |
| The view counts are kept by FastTagger. They follow a photo that you rename or move. You can set them to zero after a question. | | A view count is never written into the photo. |

### File commands

| FastTagger | FastPhotoTagger | Why |
|---|---|---|
| You can rename and move photos with pending changes. The changes follow the photo. Only a delete is refused. | Allows no file command. | No staged edit is lost. |
| No file is ever overwritten. Photos whose name is used stay. The others move. | Has "Replace all". | No data loss. |
| A deleted photo goes to the trash of the system. If there is no trash, the photo stays. | Deletes the photo permanently. | You can restore it. |
| The retained originals, the journal and the pending changes follow a photo. If they cannot, the command is refused with the reason. | Has none of them. | |
| Rotate left and Rotate right are staged. Write writes the turn, as any edit. | Writes the turn immediately. | All writes go through Pending Changes. See "Rotation". |

### MultiTagger

| FastTagger | FastPhotoTagger | Why |
|---|---|---|
| With several photos, a box is ticked when all photos have the value, and half ticked when some have it. You can untick it. | Shows no ticks and only appends. | The same as in the keyword panel. |
| The MultiTagger ticks only keyword fields. The boxes of other fields show the values and are off. | Writes all fields. | The window edits keywords. |
| **Save Lists** is the only command that writes the list file. It writes over the file that it read, and keeps the earlier file. Selecting photos does not add their values to a list. | Adds the values of selected photos to the list. | A list changes only when you tell it to. |
| The MultiTagger is next to the photos, not in a separate window. It keeps the order of the list file. | Has its own window. | One grid and one selection. |

### Command Builder

| FastTagger | FastPhotoTagger | Why |
|---|---|---|
| The Command Builder (Ctrl-E) has one form for each command. It has no command line and no history. Keywords from a form are staged, and Write writes them with a retained original. | Its commands write the photos immediately. | All writes go through Pending Changes. |
| Copy from a reference photo and import from a CSV file change keyword fields only. You can add the copied keywords to the keywords of each photo. | | The window edits keywords. |
| The export writes the CSV file itself: one row for each photo, one column for each field, `; ` between list items, an empty cell for a missing value. | The user copies ExifTool's output into a file. A missing value is `''`. | |
| The import finds a row by the full path of the photo, without case. It removes white space around keywords. A photo that two rows name is not changed, and is named. | ExifTool keeps the spaces and uses the last row. | No guess. |
| The rename by date uses the date taken (`DateTimeOriginal` first). It shows each new name before it renames. `a.jpg` and `A.JPG` are one name. It overwrites nothing and keeps pending changes with the photo. | The example uses `CreateDate`. ExifTool on Linux can make `x.JPG` next to `x.jpg`. | |
| The check is FastTagger's own. It tells if FastTagger reads the photo to the end, if the keywords can be edited, and what an edit would announce. | ExifTool's validation. | The check tells what FastTagger can do with the photo. |

### Settings

| FastTagger | FastPhotoTagger | Why |
|---|---|---|
| "Import Settings…" shows what the file holds and what will change. It changes nothing before **Confirm and apply**. Fields replace your fields. Keyword lists and abbreviations are added, unless you tell it to replace them. | | You see the result first. |
| **Keep Settings Next to the Program** keeps only the settings in a file next to the program. The staged changes, the journal and the retained originals stay on the computer. | Keeps its database next to the program too. | A write does not depend on a USB stick that you can remove. |

## What is written to a photo

- **Only the tags of the field, and fixed side effects.** Each write has a list of the tags that it
  can change. FastTagger reads the new file again. It compares it with the photo tag by tag and
  segment by segment. If anything else is different, the write stops. The picture data must be the
  same, byte for byte.
- **All other bytes stay**, also in the XMP packet and in the IPTC block: their toolkit note, their
  format, their padding and their order.
- **`MWG:Keywords`** writes `XMP-dc:Subject` and `IPTC:Keywords` with the same list. In a photo
  without IPTC, keywords make the IPTC block and its digest, as in FastPhotoTagger. The review shows
  both. When you remove all keywords, FastTagger makes no block. It removes a block that then holds
  nothing.
- **The IPTC limit is the limit of the Keywords field.** A keyword in IPTC can have 64 bytes. This
  is the limit in each photo, also in a photo that has a longer keyword in XMP only. You can edit
  such a field when you remove that keyword.
- **Side effects that are allowed and checked:**
  - In an edit through `MWG:Keywords`, the IPTC digest follows the IPTC block. In an edit of one
    IPTC tag, the digest stays. Thus a digest that was correct is then incorrect.
  - An IPTC block whose text you edit gets the declaration that its text is UTF-8, if it has none.
  - A block without tags is removed.
  - A new XMP packet gets the toolkit note of FastTagger. An existing packet keeps its own note.
- **The modification time is the time of the write**, as with FastPhotoTagger. Backup programs find
  the photo changed. A restore also restores the time of the earlier version. The
  permissions, the account that owns the file, extended attributes, access control lists and named
  streams stay. The creation time stays, except on Linux.
- **No `_original` file** is left next to the photo. Each write makes and checks a copy of the
  original in `.fasttagger/originals` in the folder of the photo, before it replaces the photo.
  The copy stays while a write or a restore of its photo is not complete.
- **The setting "Keep a copy of each original after a write"** (Settings, tab Writing) is off in a
  new installation. It is mainly for checking the writes. When it is off, the write removes its copy
  when the photo is written and on the disk. The menu then shows **Restore last write (no copy
  kept)** for the photo. A write that is not complete keeps its copy. A restore keeps its copy too.
  When the setting is on, each write keeps its copy. The page **Retained Originals** shows what is
  kept, by folder and batch. It removes copies when you tell it to, after a question. When you
  remove the copies of the last write, you cannot restore that write. An agent cannot turn the
  setting off.
- **Versions 0.1.2 and earlier** had the setting on by default, and saved it as on. FastTagger reads
  such saved settings as off, one time. When you turn the setting on again and save, it stays on.
  The copies that the earlier version kept stay until you remove them in Retained Originals.
- **A complete write leaves no file of FastTagger next to the photos.** This applies to each file
  system, also to a network share. With the setting off, the folder `.fasttagger` goes too when
  nothing is left in it. With the setting on, it holds only the retained originals.
- **No other program writes or reads the photo.** FastTagger does all the work itself.

## Data after the end of the image

Many cameras and phones keep more data after the picture: a preview, a gain map, a second view,
or a block of the maker. An edit changes the length of the metadata before this data, so the data
moves. FastPhotoTagger (through ExifTool) writes such a photo without a check. FastTagger writes it
too. It keeps the data byte for byte, and the review tells before the write what can be incorrect
after it.

| After the end of the image | How FastTagger finds it | What FastTagger does |
|---|---|---|
| More images that the index of the photo lists (MPF, the multi-picture format of cameras and phones) | The index gives the distance of each image from the index. | Writes the photo. The index stays byte for byte. If the edit is before the index, the index still finds each image. An edit between the index and the images is announced. |
| An index that is there two times, that FastTagger cannot read, or that does not find complete images | | Writes and announces it. FastTagger cannot tell if the edit makes the index incorrect. |
| A further image that no index lists | FastTagger reads after the first image. | Writes it. The edit is announced if the photo has a maker note or a segment of an unknown kind, because these can hold the position of the image. |
| Samsung's trailer | A directory at the end of the file gives the distance of each block. | Writes it. Nothing is announced if the directory accounts for each byte of the trailer. |
| AFCP (AXS File Concatenation Protocol) | Positions from the start of the file. | **Read-only.** ExifTool corrects these positions in each file that it writes. FastTagger does not. Thus its result would keep less. |
| Other data (the film of a motion photo, blocks of other makers, padding) | Not known. | Writes and announces it. |

In each case, the data after the image is the same in the new file, byte for byte. FastTagger
searches the EXIF block (with its maker note), the camera text and each segment of an unknown kind
for the position of that data. The review announces what it finds.

What ExifTool 13.64 does with such a photo was measured:

- It keeps the data after the image byte for byte, but it corrects the AFCP positions.
- **It never corrects the index.** It writes an XMP packet or an IPTC block where it is, and it
  puts a new one after the EXIF block. If that place is before the index, the index and the images
  move together, and the index stays correct. If the place is after the index, the index then
  points to an incorrect place, and ExifTool tells nothing. FastTagger tells this before the write,
  and its check of the new file measures it.
- The index also records the length of the first image. ExifTool does not change this number, so
  after a write it is incorrect. FastTagger does not change it either.

FastTagger recognizes a GoPro settings segment (APP6, the GPMF format of GoPro) when all of it
reads as GPMF. This format has no positions in the file, so an edit can move the segment.

## Camera segments of an unknown kind

Some cameras and phones write APP segments that no specification describes. An edit of the
metadata before such a segment moves it. FastPhotoTagger (through ExifTool) moves it without a
check. FastTagger moves the segment with its bytes and its order unchanged. The review tells before
the write what the move can make incorrect. After the write, FastTagger compares what moved with
what it announced.

| The segment | What FastTagger does |
|---|---|
| 1. Only zero bytes | Moves it. It cannot hold a position. |
| 2. Samsung's camera block (APP4 to APP9), recognized by its content | Moves it. It is a copy of the data of the camera processor about the shot. |
| 3. Other segments, and stray bytes between two segments | Moves them. The edit is announced if a number in them is a number that the edit would make incorrect, also by chance. |
| 4. SPIFF, SEAL, SCALADO, and content credentials (JUMBF) | Moves them, and announces the edit. |
| 5. All of these | FastTagger searches the EXIF block and its maker note for the place of the segment. It announces a hit. |

Rules 3 and 5 are a search, not a proof. They do not find a position that is stored with 16 or 24
bits, in other units or in a table. In a small photo without an EXIF block, a hit by chance is
probable, because the positions are small numbers.

## The EXIF block

Cameras put the EXIF block before all other metadata. FastPhotoTagger (through ExifTool) puts XMP
and IPTC after it, so an edit does not move it. Some programs put other data before the EXIF block.
Then an edit there moves the block as one unit. Its bytes do not change.

- **Without a maker note**, the block can move. The places that EXIF defines (of the thumbnail, of
  the strips of a picture) count from the header of the block. The check of the new file makes sure
  that each of them moved by the same distance as the block. Any other change stops the write.
- **With a maker note**, FastTagger writes the edit and announces it when it moves the block. The
  note belongs to the maker of the camera. Its numbers can count from the start of the file.
  FastTagger does not decode it, and no search can tell. FastTagger searches each directory
  for a note, because ExifTool decodes a note in each directory.
- A new container goes after the EXIF block, where ExifTool puts it. Thus an edit of a photo whose
  block is after a comment or another segment moves nothing, and is not announced.

## What ExifTool does with the structure

This section records what ExifTool 13.64 does with an edit of one XMP or IPTC tag, for each
structure of a JPEG, and the rule of FastTagger. It was measured on generated files and on copies
of real photos. The tests in `crates/fasttagger-core/tests/pipeline.rs` compare the table with
ExifTool each time they run.

The rule: a structure is no reason to refuse an edit when ExifTool writes the file and the result of
FastTagger keeps at least what the result of ExifTool keeps.

"Kept" means byte for byte. Each segment moves when the edit is before it.

| Structure | What ExifTool does | What FastTagger does |
|---|---|---|
| A segment of an unknown kind (with or without a number that the edit makes incorrect) | Writes it. The segment is kept and moves. | Writes it. A number that the edit makes incorrect is announced. |
| Only zero bytes; Samsung's camera block | Writes it. Kept, moves. | Writes it. Nothing is announced. |
| SPIFF, SEAL, SCALADO | Writes it. Kept, moves. | Writes and announces it. |
| Content credentials (JUMBF, C2PA), in one or more segments | Writes it. Kept, moves. No warning. | Writes and announces it: the signature is then not correct. |
| The place of a segment in the EXIF block | Writes it. The EXIF block is kept. | Writes and announces it. |
| An EXIF block with a maker note, with an edited container before it | Writes it. The block moves and its bytes are kept. It does not correct a preview pointer of a note. | Writes and announces it. |
| A new container, and an EXIF block with a maker note after a comment or another segment | Puts the container after the block. The block stays where it is. | The same place. |
| A new IPTC block in an edit that removes the XMP packet | Puts it next to the packet. APP0 segments after the packet stay after it. It goes before stray bytes that were after the packet. | The same place, but after such stray bytes. |
| Several EXIF blocks | Keeps all. | Writes them. Refuses the edit if it would move only some of them. |
| More images (MPF), with the index before the edit | Kept. They move with the images. | Writes it. |
| MPF: an edit between the index and its images; an index that cannot be read, that is there two times, or that does not find its images | Writes it. The index is kept and not corrected. It tells nothing. | Writes and announces it. |
| Data after the image that is not recognized (film, padding, text, blocks of other makers), and an image that no index lists | Keeps it byte for byte, also zeros, 0xFF bytes and random bytes. The trailer moves. | Writes and announces it. Keeps it byte for byte. |
| Samsung, PhotoMechanic and FotoStation trailers | Kept as they are. | Writes them. The last two are data that is not recognized. |
| AFCP | Corrects the positions in it. | **Refuses it.** |
| A list of image resources (Photoshop) that is split over several segments, one directly after the other | XMP edit: keeps all segments. IPTC edit: joins the list into one segment where the first segment was, with each other resource kept in its order. It removes fill bytes between the segments. Stray bytes go before the list. | Writes the same resources, tags and places as ExifTool. The bytes between the segments stay, after the list. An edit that changes nothing in the list leaves it split. |
| Such a list that does not fit into one segment; a list that an edit makes too long; a new list longer than one segment | Cuts the list where a segment is full (65,519 bytes). The segments are directly one after the other. | Writes the same Photoshop segments as ExifTool, byte for byte, when the block declares UTF-8. The review tells it. Refuses a list longer than 2 MiB. |
| Photoshop segments with another segment, or a marker without content, between them | Edits each as a list of its own. A list without an IPTC block gets a second block with only the new keyword. | Writes only the list with the IPTC block (or the first list if no list has a block), and the digest in that list. No second block. All other lists stay as they are. |
| A resource that the other segment cuts | Reads what is complete. Refuses an IPTC edit. Writes an XMP edit. | Shows it as present and not decoded. Read-only. |
| An XMP packet between two such lists, in an edit that removes the packet, where the first list does not have the padding that it needs | Writes it. The two lists join, and it then reads no resource and no IPTC of its result. | Refuses it, with the reason. An edit that keeps the packet is written. |
| Several IPTC digests, in one list or in several | Its reader uses the last digest. A new digest replaces all with one. An IPTC edit without a new digest keeps all. | Writes it. The last digest counts. An edit that updates the digest updates each digest where it is. |
| Two IPTC blocks, in one segment, in two segments of one list, or in two lists | Shows the first as `IPTC` and the second as `IPTC2`. Edits each block from its own values. A replace gives each block the same value. | Writes the photo as ExifTool writes it. The review tells that the photo has two blocks. Refuses the edit if the text of one block is not UTF-8, or if there are more than 16 blocks. |
| Photoshop segments that are not a list, alone or together | IPTC edit: refuses it. | Refuses it. |
| More than one XMP segment | An edit of one segment has no effect where a reader looks, or the packets are merged. | Refuses it. |
| Extended XMP that is not complete | Refuses it, or writes the standard packet and **drops** what does not fit. | Refuses it: FastTagger cannot read it to the end. Complete extended XMP is edited. |
| IPTC text in an 8-bit code page or in another declared character set | Writes a new value in the character set of its option. Keeps the old values and the declaration. | Writes it where nothing is a guess. Keeps the old values and the declaration. Refuses the rest. See "IPTC text in another coding". |
| Fill bytes (0xFF before a marker) before the image data | Removes them. | Keeps them, with each other byte. |
| Stray bytes (other bytes after a segment, up to the next 0xFF) | Keeps them after their segment. A new container goes after them. | Keeps them at the same place. A number in them that the edit makes incorrect is announced. |
| Stray bytes directly after the start of the file, or a fill byte with bytes after it that are not a marker | Refuses the file. | Refuses it. Also refuses an edit that would make such a file. |
| Markers without content (FF 00, TEM, RST) before the image data | Keeps them. A new container goes before them. | Keeps them. A new container goes at the same place. |
| A second start of the image (SOI) before the image data | Refuses the file. | Refuses it. |
| A file that is cut | Refuses it. | Refuses it. |

Not measured: trailers that the ExifTool documentation names but that could not be made for the
tests (Canon VRD, Vivo, OnePlus, Google, Insta360, NikonApp, SonyHiddenData, MIE). FastTagger keeps
their bytes and announces them as data that it does not recognize.

## IPTC text in another coding

An IPTC block declares the character set of its text (dataset `1:90`), or declares nothing.
Programs of today declare UTF-8. Older programs declared nothing and wrote the code page of their
computer, or declared another set.

What ExifTool 13.64 does with such a block was measured on generated files, in 158 edits. ExifTool
reads the block with the same option each time. It does not use the declaration.

| The edit | What ExifTool does |
|---|---|
| Any | Writes the block. All other datasets and the declaration stay byte for byte. |
| Adds or replaces a value in ASCII | Stores it as it is. |
| Adds or replaces another value, with `-charset iptc=utf8` (the setting of FastPhotoTagger) | Stores UTF-8, in any block. The block then has two codings. |
| The same, with `-charset iptc=latin` (the default of ExifTool) | Stores Windows Latin 1, in any block. A character that Latin 1 does not have becomes `?`, with a warning. |
| Removes a value from a list | Finds the value only where its bytes, read with the option, are that value. |
| Removes a tag | Removes its datasets. |
| Declares UTF-8 with the edit (FastPhotoTagger does this with each write) | The declaration becomes UTF-8. The old text stays as it was. Its letters outside ASCII can then not be read correctly. |
| `MWG:Keywords +=` where XMP has no keywords | `XMP-dc:Subject` gets only the new keyword, and the digest is updated. A program that follows the MWG rules then does not see the old keywords. |

What FastTagger does: all other datasets and the declaration stay byte for byte. Thus the result
keeps what the result of ExifTool keeps. FastTagger never writes a character whose code is not
known.

| The block | FastTagger shows the text | An edit can write | FastTagger refuses |
|---|---|---|---|
| Declares nothing, and some text is not UTF-8 (an older code page) | as Windows Latin 1, the most probable reading | ASCII. A value that the tag already has keeps its bytes. If no text outside ASCII stays (or only text that the XMP tag of the same field also has), any text, and the block then declares UTF-8. | Any other value. A change of how the remaining text is read. Writing the old text, as shown, into another tag. |
| Declares ISO 8859-1 (`ESC - A`, `ESC . A`) | as Windows Latin 1, which is the same except for the control characters | ASCII and the letters of ISO 8859-1. A value that the tag already has keeps its bytes. | Any other value. Writing a control character, as shown, into another tag. |
| Declares another set that keeps ASCII as ASCII (ISO 2022 sets for G1 to G3, or ASCII for G0) | ASCII. Other text is not decoded. | ASCII. You can replace or remove a value that is not decoded as a whole. | Any other value. `+++` and `---` on a list that is not decoded. |
| Declares anything else, or several sets | the same | nothing | Each IPTC edit. |

An edit of XMP tags does not change the IPTC block. FastTagger always makes such an edit.

What FastPhotoTagger shows and writes for such a photo was not run.

## PNG

FastTagger shows, reads and tags PNG files as it does JPEG files: in the same folders, with the same
fields and through the same transaction. The tests use 158 generated PNG files, with the metadata of
all JPEG tests. FastTagger and ExifTool read and write each of them. The tests also use damaged
files, and the full recovery tests run again on PNG files.

What each program writes into a PNG for keywords:

| | ExifTool 13.64 | FastPhotoTagger 4.3 | FastTagger |
|---|---|---|---|
| `XMP-dc:Subject` | an `iTXt` chunk with the keyword `XML:com.adobe.xmp`, not compressed, no language, directly before the image data | the same | the same |
| `IPTC:Keywords` in a PNG without IPTC | a list of image resources as the raw profile `iptc` in a `zTXt` chunk, before the XMP, with a warning that this is not a standard | the same, with the declaration of UTF-8 | the same, with the declaration of UTF-8 |
| `MWG:Keywords` in a PNG without IPTC | XMP only | XMP and IPTC | XMP and IPTC |
| `MWG:Keywords` in a PNG with IPTC | both | both | both |
| The IPTC digest | never written | never written | never written |
| `MWG:Keywords` is shown from | the XMP tag only | the XMP tag only | the XMP tag, and the IPTC tag if XMP has no keywords |
| A compressed packet, or a packet in a `tEXt` or `zTXt` chunk | becomes the standard chunk | (compressed) the same | the same |
| A packet in a raw profile (ImageMagick) | edited there, and a second packet is made | not run | becomes the standard chunk: one packet |
| The same IPTC block in two raw profiles (ImageMagick 7) | both edited | not run | both edited |
| IPTC only in the raw profile `8bim` | edited there, and a profile `iptc` is made | not run | edited there |
| Text chunks, EXIF and packets after the image data | moved before the image data | (a packet) moved before the image data | stay where they are |
| Apple's `iDOT` chunk before the image data | a new chunk goes between the two | not run | a new chunk goes before both |
| Other chunks, animations, unknown chunks, the image data, bytes after the end | stay | stay | stay, checked byte for byte |
| More than one packet | both edited | not run | read-only |
| An incorrect checksum, a cut file, no end of the image | refused (with the option `-m`, which FastPhotoTagger uses, an incorrect checksum is written and stays incorrect) | not run | read-only |
| A PNG with the name of a JPEG, or the opposite | refused | not run | shown, read-only |

- **The IPTC limit of 64 bytes for a keyword applies to PNG too**, because keywords go to XMP and
  to IPTC.
- **What other programs read.** The XMP specification names this chunk for XMP in a PNG. IPTC in a
  PNG has no standard. ExifTool, ImageMagick and some other programs read the raw profile.
- **What the review announces** for a PNG:
  - content credentials (`caBX`) and a signature (`dSIG`, SEAL),
  - an `iDOT` whose distance changes,
  - an EXIF block with a maker note that moves,
  - bytes after the end of the image.

  Nothing else in a PNG holds a position or a signature that FastTagger knows.
- **What FastTagger shows:** each kind of PNG that its decoder reads. It applies the EXIF
  orientation if the EXIF block is before the image data, and the colour profile. Transparent areas
  show on white. Without a profile, the colours are sRGB. Gamma and chromaticities (`gAMA`, `cHRM`)
  are not applied. Of an animation, FastTagger shows the first picture. A PNG of more than 400
  million pixels is not shown.
- **Search.** The search index holds PNG files too. It does not read tags after the image data.
- **The window.** A folder with JPEG, PNG and HEIC files is listed, shown, tagged with one edit,
  written and restored as one batch.

## HEIC

FastTagger lists, reads, tags, searches and restores HEIC files as it does JPEG files: in the same
folders, with the same fields and through the same transaction. A HEIC has no IPTC. The tests use
113 generated HEIC files, with the metadata of all JPEG tests. FastTagger and ExifTool read and
write each of them. Each test run also writes 1,000 or more random layouts and compares them with
the source. The tests also use damaged files, and the full recovery tests run again on HEIC files.

| | ExifTool 13.64 | FastPhotoTagger 4.3 | FastTagger |
|---|---|---|---|
| Listed | `.heic`, `.heif`, `.hif` | `.heic` only, as an empty page | all three |
| The picture | not its task | an empty page, also with a JPEG thumbnail in the EXIF block | the JPEG thumbnail of the EXIF block, if it is large enough; if not, the decoder of the system. If there is no decoder, one line tells why. See "Pictures" below. |
| `XMP-dc:Subject`, `MWG:Keywords` | an item with the packet | the same | the same |
| `IPTC:Keywords` only (the Keywords field of FastPhotoTagger) | nothing, without a warning | "Error on write" | reads and writes `XMP-dc:Subject`. The review says "IPTC cannot be stored in a HEIC; written as XMP keywords." |
| Fields with `IPTC:Keywords` and XMP tags | the XMP tag only | not run | the XMP tags, with the same sentence in the review |
| `IPTC:Caption-Abstract` only (the Caption field of FastPhotoTagger) | nothing, without a warning | not run | reads and writes `XMP-dc:Description` in the default language. The other languages are kept. The IPTC limit of 2,000 bytes does not apply. The review says "IPTC cannot be stored in a HEIC; written as XMP description." |
| Fields with `IPTC:Caption-Abstract` and XMP tags | the XMP tag only | not run | the XMP tags, with the same sentence in the review |
| `XMP:Title` (the Title field of FastPhotoTagger) | `XMP-dc:Title` | not run | the same |
| Fields with another IPTC tag | nothing, without a warning | not run | refused, with the reason |
| A new packet | a hidden item, first in the media data, with 2,424 bytes of white space | not compared | the same. The white space keeps the packet readable next to EXIF (below). |
| The number of a new item | the highest item number plus one, also if a group has that number | not run | the next number that no item, group, track or reference has |
| An existing packet | replaced where it is | not compared | the same |
| A compressed packet | stays compressed | not run | stays compressed |
| A packet that becomes empty | an item without bytes | not run | stays, without a tag |
| The packet of another picture (a gain map) | stays | not run | stays |
| Media data before other boxes | moved after them | not run | stays where it is |
| Positions in the tables and in a film | corrected. In 14 of 1,000 random layouts, an item was damaged. | not run | corrected, and each byte of the new file is checked |
| The film of a motion photo, Samsung's part | stay last | Samsung's part before the media data | stay last, byte for byte |
| Zeros after the last box | kept or removed (seven zeros: refused) | not run | kept |
| Other bytes there; fragments, indexes and encrypted films; items made of items | refused | not run | read-only |
| Two packets; a packet that does not tell which picture it is for; a packet in a `uuid` box or in a film | written, with a second packet | not run | read-only |
| A position that EXIF gives (`ThumbnailOffset`) | too high: it adds the place of the EXIF item two times | as ExifTool | the correct position |
| A turn (`QuickTime:Rotation`) | changes the first `irot` of the file, for any item, and makes none if there is none | refused: "heic: This operation is not supported." | the rotation of the picture, and of its thumbnails and auxiliary pictures by the same quarter. See "Rotation". |

- **What other programs read.** The HEIF and XMP specifications name this item for XMP. Windows
  shows the keywords of such a file.
- **ExifTool and two numbers.** ExifTool shows no directory of a file two times. It knows a
  directory by a number. For a packet this number is three times the place of the packet. For an
  EXIF item it is two times its place plus the place of the directory in it. If the two numbers are
  the same, ExifTool shows only one, with the warning "pointer references previous … directory".
  Phones without a packet have EXIF first in the media data, directly after a new packet. Thus, in
  some hundreds of photos, one photo would lose its keywords or its EXIF for ExifTool and
  FastPhotoTagger. The white space of a new packet prevents this. An edit of a packet that another
  program wrote can still meet it. No byte of the file is incorrect then.
- **What the review announces** for a HEIC: content credentials, and a number that is the position
  of something that the edit moves. FastTagger searches maker notes, boxes and items of an
  unknown kind for such numbers. The
  first packet always moves EXIF, and the maker notes of phones count from themselves. Thus a maker
  note without such a number is not announced. Sony's HIF files have their data at round positions,
  and their maker notes have such numbers by chance. These are announced.
- **Public sample files.** FastTagger was tried one time on 186 public HEIC files. They are photos
  of Apple (iPhone 7 to 15 Pro, Vision Pro), Samsung (S10+, S24 FE, S24 Ultra, S25 Ultra), Sony,
  Nikon, DJI and Xiaomi, and the conformance files of Nokia. FastTagger wrote 149 of them. In each,
  all bytes outside the packet were kept. libheif decodes the same pixels before and after the
  write. ExifTool reads the keywords and no other change. FastTagger did not write the other 37:
  - 29 do not hold a still picture coded with HEVC (VVC, image sequences, `mif3`),
  - 7 are damaged or cut,
  - one has a packet that is not UTF-8.

### Pictures

FastTagger contains no HEVC decoder. It shows a HEIC picture in this order:

1. The JPEG thumbnail of the EXIF block, if it is at least as large as the cell and has the shape
   of the picture. This needs no decoder of the system. Thus the HEIC files of a camera show a
   picture on Linux too.
2. The thumbnail of the file (`thmb`), through the decoder of the system, if it is large enough.
3. The picture, through the decoder of the system.

FastTagger does not show a HEIC of more than 128 MB, or of more than 120 million pixels. A HEIC
turns by its `irot` and `imir`, never by its EXIF orientation. WIC also ignores the EXIF
orientation. WIC turns before it mirrors, in all files. The specification and libheif use the order
of the file. This is different only in a file that mirrors first.

- **Windows.** FastTagger uses WIC with the HEIF Image Extensions and the HEVC Video Extensions of
  the Microsoft Store. Without the HEIF extension, the cell says "no HEIF decoder". With it but
  without HEVC, the cell says "no HEVC decoder". The larger view tells which extension to install.
  With both, the picture shows, with the same pixels that other programs read through WIC. FastTagger
  asks again after 30 seconds if an extension is missing. Thus it uses an extension that you install
  while it runs.
- **Colours.** For a picture that does not tell how its colours are coded, WIC gives other values
  than libheif. FastTagger shows what the decoder gives.
- **macOS.** FastTagger uses ImageIO.
- **Linux.** There is no decoder. The cell says "no HEIC decoder", unless the EXIF block has a
  thumbnail.

## Rotation

Rotate left and Rotate right are the first two lines of the photo menu, with the keys Ctrl-Shift-L
and Ctrl-Shift-R. A turn is staged, as an edit of a field, for each selected photo. The grid, the
preview and the larger view show the turned photo immediately. The slideshow shows the photo as it
is written. Four turns in the same direction are no change. Write writes the turn through the
transaction, as each edit. Restore restores the photo byte for byte. FastPhotoTagger writes a
turn immediately.

FastTagger never codes the picture data again. A turn changes only the EXIF orientation (tag 274 in
IFD0), or the rotation of the picture in a HEIC.

- **JPEG with an orientation.** FastTagger changes its two bytes. Nothing else in the file changes.
- **JPEG with an EXIF block without an orientation.** A copy of IFD0 with the orientation goes after
  the block, and the header of the block points to it. All data before it stays where it is, so a
  maker note, a thumbnail and the other directories stay correct. The first IFD0 stays as unused
  bytes.
- **JPEG without EXIF.** A new EXIF segment after the APP0 segments, where ExifTool puts it. It has
  only IFD0 with the orientation (Motorola byte order). ExifTool and FastPhotoTagger also add four
  tags of resolution and colour positions. FastTagger does not.
- **PNG.** The orientation in the `eXIf` chunk, as in a JPEG, or a new `eXIf` chunk before the image
  data. FastPhotoTagger refuses a PNG. FastTagger refuses an EXIF block in a text chunk
  (ImageMagick's raw profile), more than one EXIF block, and an EXIF block after the image data.
- **HEIC.** The rotation of the picture (`irot`). Programs that read a HEIC use this rotation, not
  the EXIF orientation. FastTagger shows and turns the orientation of the rotation and the mirror
  (`imir`), which ExifTool reads as `QuickTime:Rotation` and `QuickTime:Mirroring`. A mirror stays.
  - The thumbnails (`thmb`) and the auxiliary pictures (`auxl`: depth, alpha, a gain map) turn by
    the same quarter, so each stays as it was in relation to the picture.
  - The alternatives of the picture (a group `altr`) and the other picture of a stereo pair (`ster`)
    turn with the picture.
  - A tone-mapped picture made from the picture and a gain map (`tmap`, on newer Samsung and Apple
    phones) keeps its own rotation. It gets the size of the turned picture. The gain map turns.
  - Each other byte stays, in its order. Each position after the tables follows.
  - The EXIF block stays byte for byte, with its orientation. ExifTool and FastPhotoTagger then
    still show the old EXIF orientation.
  - FastTagger refuses these HEIC files, with the reason:
    - another picture made from the picture (an overlay, a grid), which a program can show in its
      place,
    - a tone-mapped picture that is cropped, mirrored or scaled, or not as large as the picture,
    - a picture that is the thumbnail or auxiliary picture of another picture,
    - a group of another kind (a burst), or a group with a part that does not turn,
    - a crop, a rotation and a mirror that are not one each, in that order,
    - a scaled picture,
    - properties that FastTagger cannot read, and a table of properties without space.
  - ExifTool 13.64 changes the first `irot` of the file, for any item, and makes none if there is
    none. Its result is not a reference here. FastPhotoTagger refuses a HEIC.
- **Refused for all formats** when you stage the turn:
  - a photo whose XMP packet also holds an orientation (`tiff:Orientation`), because the two would
    then be different,
  - a JPEG with two EXIF segments,
  - an orientation that is not one of the eight values, or not one 16-bit number.
- FastTagger never removes the orientation. If you empty a field with this tag, FastTagger refuses
  it.
- **No IPTC block** is made or changed by a turn. FastPhotoTagger declares the IPTC block UTF-8, and
  makes a block if there is none.

Tests: generated photos, with ExifTool reading the written photos and each step of the transaction
interrupted. For HEIC also: each state of rotation and mirror turned in both directions, random
layouts, and each bit of a turned file changed to show that the check finds it. FastTagger turned
108 of the 186 public HEIC files and 10 files with a tone-mapped picture or a group. libheif shows
each one turned. On Windows, WIC also shows them turned.

## What Windows reads

The test `crates/fasttagger-core/tests/windows_properties.rs` writes a JPEG, a PNG and a HEIC with
two sets of fields. The first set is the fields of FastTagger. The second set is the three fields
of a new FastPhotoTagger installation: Caption `IPTC:Caption-Abstract`, Keywords `IPTC:Keywords`
and Title `XMP:Title`. Then the test asks Windows for
System.Keywords, System.Title and System.Comment, in two ways:

- **File Explorer:** the item of the shell, through `Shell.Application`.
- **Photos** (and the other apps of the Store): `StorageFile.Properties.RetrievePropertiesAsync`.

Both ways use the property handler of Windows for the file type, and both gave the same answers.
The staged values were three keywords (`river`, `Zürich`, `São Paulo`), a title with a ü, and a
caption of one line. Measured in a Windows 11 virtual machine, in three states of the HEIC
extensions: none, HEIF, HEIF and HEVC.

| | Keywords | Title | Caption (System.Comment) |
|---|---|---|---|
| JPEG, both sets of fields | as staged, in order, with the letters outside ASCII | as staged | **not shown** |
| PNG, fields of FastTagger (XMP) | as staged | as staged | **not shown** |
| PNG, fields of FastPhotoTagger (Keywords `IPTC:Keywords`) | **not shown** | as staged (XMP) | **not shown** |
| HEIC, without the HEIF extension | **not shown** (Windows has no handler for the file) | **not shown** | **not shown** |
| HEIC, with the HEIF extension (with or without HEVC), both sets of fields | as staged | as staged | **not shown** |

What this means:

- **Windows never shows the caption as System.Comment**, in any format and from either tag (XMP
  `dc:description`, IPTC `Caption-Abstract`). The "Comments" column of File Explorer and the details
  in Photos do not show the caption. This is how Windows maps the tags. FastPhotoTagger writes the
  same bytes. Other properties and apps were not measured.
- **Windows reads the keywords of a PNG from XMP, not from IPTC.** The Keywords field of FastTagger
  (`MWG:Keywords`) writes XMP and IPTC into a PNG, and Windows shows them from XMP. The default
  Keywords field of FastPhotoTagger (`IPTC:Keywords`) writes only the raw IPTC profile, which
  Windows does not read. Thus a PNG tagged with that field shows no keywords in File Explorer or
  Photos, with FastPhotoTagger and with FastTagger. The file is correct. A field with an XMP tag
  shows the keywords.
- **Windows shows nothing of a HEIC without the HEIF extension** of the Microsoft Store. With it,
  Windows shows the keywords and the title. In a HEIC, the IPTC fields of FastPhotoTagger are
  written as XMP.
- A HEIC with only the HEVC extension was not measured.

Lightroom, Photo Mechanic and Bridge were not tested.

## Known limitations

### Platforms and folders

- FastTagger was tested more on Linux and Windows than on macOS. The tests ran on Linux and in a
  Windows 11 virtual machine. A run in a virtual machine is not the same as a real desktop.
- FastTagger decides if it can write photos in a folder from a check of that folder, not from the
  name of the file system.
- **A network share or a synchronized folder has no protection against a program on another
  computer.** The lock of FastTagger is visible only to the programs of one computer. FastTagger
  finds a write that another computer completed, with a check immediately before the replace. The
  write is then a conflict. FastTagger cannot find a write at the same instant.
- **On a drive without permissions (exFAT, FAT), the folder `.fasttagger` next to the photos is as
  readable as the photos.** It holds the retained originals. FastTagger refuses to keep its own
  data (`--data-dir`) on such a drive.
- Photos that a synchronization program (OneDrive and similar) manages are read-only, each by its
  own mark. A new photo in such a folder that does not have the mark yet can be changed. No real
  synchronization program was tested.
- A check that passes does not prove that a photo survives a power cut. No check can prove this.
- FastTagger is not signed by Apple or Microsoft yet. There is no installer for Windows. Use Scoop,
  winget or the zip file.

### Windows

- A replace on Windows keeps the replaced photo next to the photo, as
  `<name>.fasttagger-api-<transaction id>`. The write removes this file when the new photo and the
  retained original are on the disk, on each file system. On a network share that cannot force a
  folder to the disk, the files are forced to the disk. The power of a test computer was cut during
  writes on NTFS and exFAT. The file stays in these conditions:
  - Another program holds it.
  - The retained original is missing.
  - FastTagger stopped at that moment.

  On exFAT, a file that has the bytes, the times and the flags of such a file, under its name, is
  removed too. exFAT gives a file no number that stays after a rename, so FastTagger cannot tell
  the two files apart. The retained original has the same bytes.

  The page **Retained Originals** shows these files as "Replaced photos". It removes them when you tell it to, under the same conditions. It never removes a file without a
  record, for example after a power cut. The photo grid does not show these files.
- On exFAT, Windows stores the time of a write in steps of two seconds, rounded up. A photo that
  you just wrote can show a time up to two seconds in the future. Two writes can have the same time.
- FastTagger does not write a photo that another program has open without sharing its deletion
  (`FILE_SHARE_DELETE`). Many viewers and editors open files this way. A replace deletes the old
  file, so Windows refuses the replace. The message tells that another program has the photo open.
  The edit stays staged. The same write works when the photo is free.
- A virus scanner that reads the new file or the photo at the moment of the replace, without sharing
  its deletion, makes the replace fail. The photo then stays as it was. Microsoft Defender with
  real-time protection did not stop a write in the tests.
- More photos are read-only on Windows:
  - a photo with extended attributes,
  - a photo of another account,
  - a photo that is compressed, encrypted or sparse by itself,
  - a cloud file and a reparse point,
  - a photo with a name of more than 207 characters.
- FastTagger recognizes a folder that OneDrive or a similar program synchronizes only by the marks
  that the program puts on files and folders. Without these marks, the folder is like each other
  folder, and the program can upload each replaced photo.
- **On a Samba share (a NAS, a Linux server), FastTagger on Windows cannot see that a photo has a
  second name (a hard link).** Thus it writes such a photo, and does not refuse it. The photo gets
  its new version under the name that FastTagger wrote. The other name still shows the old version,
  as a separate file. Nothing of the photo is lost, but the two names no longer show the same photo.
  A rename or a move changes only the name that FastTagger was given. On NTFS and on Linux,
  FastTagger sees the second name and refuses such a photo.
- The power was cut only in a virtual machine on NTFS: no photo was lost or damaged. A power cut
  can undo the last write. It can also lose the record of FastTagger: the photo then shows as a
  conflict, or you must make the edit again. A disk that loses its own cache at a power cut was not
  tested.
- On an exFAT or FAT drive, a power cut during a write can leave errors in the folders of the drive.
  Windows then marks the drive for a check. Until Windows has scanned and fixed the drive (its
  Properties, Tools, Check), FastTagger keeps the working files of interrupted writes there. Before
  that repair, their removal could free the space of a photo.

### macOS

- **FastTagger writes photos on a NAS over SMB and on an exFAT drive (an SD card, a USB disk). But
  it does not restore a photo that is missing there.** macOS 26 has no rename that refuses to
  overwrite a file on these volumes. A write and a restore of a photo that is there do not need such
  a rename, so they work. The rename is necessary only to restore a missing photo after a crash
  without overwriting a new file. FastTagger refuses this there. The Recovery view tells why. The
  retained copy stays under **Retained Originals**, and you can copy it to the folder yourself. The panel
  tells this one time for such a folder.
- For the same reason, FastTagger cannot rename or move a photo inside such a drive or share. It
  copies or moves nothing into it. The MultiTagger cannot save a new list file there. Each is refused
  with the reason, and the photo stays where it is.
- On exFAT, FAT and many network shares, macOS keeps the extended attributes of a file in a separate
  file next to it: `._` and the name of the file (AppleDouble). FastTagger never shows such a file
  as a photo, on any system, and does not index it. macOS renames and removes such a file with its
  photo. Windows and Linux show it as a separate file. It stays where it is when FastTagger renames,
  moves or deletes the photo there.

### Linux

- On Linux, an SMB mount is refused, because the system does not show all that the server keeps of
  a file. NFS has no rename that overwrites nothing. Thus FastTagger cannot restore a missing photo
  there. The other checks decide if it writes the photos.
- **Photos on an NTFS volume are read-only** (ntfs3 and ntfs-3g), because the system does not show
  all that NTFS keeps of a file, for example its access list and attributes.
- Photos on exFAT and FAT volumes can be changed. Their hidden, system and read-only flags are kept.
  On exFAT, a standard user cannot set "system", so a photo with that flag is read-only.
- FastTagger does not write a photo on an exFAT volume while the system knows it by a name in
  another letter case (`A.JPG` for `a.jpg`). A write would rename the photo. The message tells this.
  Remove the drive and connect it again. The edit stays staged.

### Files

- FastTagger edits JPEG, PNG and HEIC. Other formats are read-only. Photos with an XMP sidecar are
  read-only. FastTagger never writes a sidecar.
- These JPEG files are read-only:
  - a file that FastTagger cannot read to the end (a cut file, bytes between its segments, a
    Photoshop segment that is not a list),
  - a file with more than one XMP segment, or with extended XMP that is not complete,
  - a file with an AFCP trailer,
  - hard links (where the system shows them) and symbolic links,
  - write-protected files, and locked and append-only files (on a Mac `uchg`, `uappnd`; on Linux
    `chattr +i`, `+a`),
  - files that may not be deleted, because a replace deletes the old file.
- On Windows also: files whose access control list prevents a change of their content, their
  attributes or their extended attributes, and files that FastTagger may not open or read.
  FastTagger refuses these before it makes anything, with the reason.
- FastTagger also refuses these IPTC edits: more than one IPTC block where the text of one is not
  UTF-8; more than 16 IPTC blocks; Photoshop segments that are not a list together; lists longer
  than 2 MiB. It refuses an edit that removes an XMP packet between two lists that it cannot read
  together, and an edit that would move only some of several EXIF blocks. See "What ExifTool does
  with the structure".
- A photo whose XMP continues in extended segments (the large XMP of some cameras and programs)
  shows completely. You can edit the standard packet. The extended part stays byte for byte. An
  edit of a property of the extended part is refused. If the extended part is not complete, the
  photo is read-only.
- After a write, the index of further images still records the old length of the first image. A
  program that finds the second image from that number, and not from the entry of the second image,
  uses the incorrect place. This is the same after a write by FastPhotoTagger.

### Fields

- FastTagger can write 18 tags and `MWG:Keywords`. It cannot write EXIF tags, dates, GPS, ratings
  other than `XMP-xmp:Rating`, or other tags outside that list. A field with such a tag is shown and
  is read-only.
- `MWG:Creator`, `MWG:Description` and the other MWG composite tags are not supported. Only
  `MWG:Keywords` is.

### Settings

- "Import Settings…" knows the keys of FastPhotoTagger 4.3. It imports fields, pairs of keyword
  fields, keyword list files and abbreviations. It imports `autokeywords.txt` if you tick its box.
  It keeps the size and the database flag of a field, but they have no effect (except the size
  `large`).
- Of the 6 fields of a new FastPhotoTagger installation, 4 can be written. The other two
  (`Composite:ImageSize` and `MWG:DateTimeOriginal`) are read-only. FastTagger does not read their
  tags, and the field tells this.
- "Export Settings…" writes the fields, the pairs of keyword fields, the keyword list files (with
  their active state) and the abbreviations in the format of FastPhotoTagger 4.3. "Use
  Abbreviations", "Use Suggestions", the boxes of the chooser and the search folders are not in the
  file: the format has no key for them. A label or an abbreviation with a control character, or a
  tag with a space or `|`, cannot be in the file. The export then tells this and does not change an
  existing file.
- **Keep Settings Next to the Program** writes the settings into `fasttagger_settings.xml` next to
  the program (on macOS next to the `.app`). If this file is there at the start, FastTagger uses its
  settings. Each save writes this file first. If it cannot write the file, it saves nothing. Keyword
  lists and search folders on the same drive as the program are kept relative to its folder, so
  another drive letter finds them. To stop portable use, remove the file while FastTagger is closed.
- The sort, the labels and the thumbnail size are not part of the settings import.

### The window

- While a write runs, the fields of a photo that you select show only after the write ends (6
  seconds for 100 photos on Linux, 9 seconds in the Windows test VM). The window shows the progress
  meanwhile (accepted for the first release).
- **The window needs OpenGL** (2.0, or ES 2.0) on macOS and Linux. Without it, the window does not
  open and a message tells why. On Windows, FastTagger then uses DirectX 12. See "Without usable
  OpenGL".
- The Fast Tagger has no keyword list to tick from. It shows suggestions while you type.
- FastTagger can stop without a close of the window: a crash, a lost display, a stop from outside,
  a shutdown. Then it writes a line in `ends.log` in its data folder. The line holds
  no photo name and no metadata. The pending changes are there at the next start. What you ticked
  or typed but did not stage is lost.
- FastTagger keeps the recent keywords, the light or dark look and the field of the keyword panel
  in `window.json` in its data folder, when you close the window. It keeps the size of the photos,
  the order and the labels when you choose them. A second window keeps its own. It does not keep
  the grouping of several folders.
- Pictures larger than 512 pixels are not kept in the disk cache. FastTagger decodes them again at
  the next start.
- Two FastTagger windows on the same data folder see the staged edits and the writes of the other
  in about one second. You cannot correct or delete a pending change of a photo while the other
  window writes it. A field or a setting that one window saves is used by the other too. If a
  Settings page has changes that are not saved, its Save is refused, with a message.
- Settings that you change but do not save stay on the page while another page is open. They are
  lost when you close the window.
- An abbreviation is expanded where you type an entry as text. These are the entry boxes of the
  fields below the keyword panel, and the correction of a row of Pending Changes. The `+` field of the
  keyword panel expands no abbreviation. A field of size "large" has a box with several lines. Its
  line breaks become spaces when you stage it.
- FastTagger follows changes in the open folder through the notices of the system. For changes that
  another computer makes on a network drive, it sees only photos that come, go or get another name.
  It does not see a photo that is changed in place until the next change, a write, or when you open
  the folder again. No write depends on a notice.
- FastTagger converts pictures to sRGB from their colour profile (or from the Adobe RGB note of the
  EXIF block). It does not apply the colour profile of the screen. A CMYK picture without a profile
  is approximate.
- The disk cache (`thumbnails.sqlite3` in the data folder, 256 MB of pictures) keeps thumbnails of
  photos without an embedded thumbnail. It holds no file names, but it holds small pictures of the
  photos. You can delete it while FastTagger is not running.
- The page **Retained Originals** shows a retained copy without a record, and never removes it. The
  record can be in the data of another account or computer. A power cut can also lose it. The page names
  each file, so you can delete it in a file manager. The same applies to a folder that you renamed,
  moved or copied with its `.fasttagger` folder.
- The page **Retained Originals** examines only the open folders. It lists other folders from the
  records. A batch is named by its age and its first photo, not by a date.
- On Windows, the "Replaced photos" on that page have their own button. It works only while the
  retained original of the same write is there.
- If one of several open folders cannot be read, the status line names it, and the other folders
  show. A folder that you open in two ways (by itself and through a link) shows two times. A photo
  staged in both is a conflict at the write.
- You cannot drag a folder onto the window to open it.
- The larger photo view zooms up to 800 %. It shows a photo of more than 120 million pixels, or with
  a side of more than 16,384 pixels, only to fit. The wheel zooms, so two fingers on a touchpad zoom
  and do not move the picture.
- Inspect and Compare are in the menu. They have no keys of their own and no print. A search marks
  the whole cell. You select a group of cells with Shift, not by a drag. In Compare with 8 photos,
  the columns are narrow. After "Change", the cells show the old values until FastTagger reads the
  photos again.
- The MultiTagger ticks keyword fields that are set on the Settings page. A list whose tag no field
  has, or whose field holds no keywords, is shown but cannot be ticked. Its values cannot hold a line
  break, a tab, or brackets or braces around the full value. It has no key of its own. You edit a
  value with the pencil, a right click, F2 or Enter, not by typing into a box of the matrix.

### Search

- A search finds what the photos held at the last update of the index. Only **Update Index** on the
  page Search Metadata updates it, also after a write.
- The checkbox chooser of the search entries of FastPhotoTagger is not available. Type `[name]`.
- The index reads the start of each photo, up to the first scan. If a file has metadata after its
  scans, the index does not have it.
- The Metadata Explorer, its CSV export and the view counts follow the documentation of
  FastPhotoTagger only. A view is counted when "View the Photos" shows what a search found.
  FastPhotoTagger can count in another way. The explorer reads the index, so it shows what the
  photos held at the last update.
- A sort by a field reads each photo of the folder up to its image data. The folder shows by name
  until then. A sort or a label does not see metadata after the start of the image data in a photo
  of more than 256 KiB. The letters are sorted in the order of the Western and Central European
  alphabets, in each system language.

### Command Builder

- The Command Builder has the commands that write keywords or that write no photo. These are the
  keywords of a reference photo, the export to CSV, keywords from CSV, the rename by the date taken,
  and the check. These are not available: the file name into a tag, shifted dates, GPS and places, delete
  or repair metadata, typed commands.
- The export and the import use UTF-8. If a spreadsheet saves in another coding, the import refuses
  the file, with the reason. Choose "CSV UTF-8". Columns are separated by tabs or commas. If a
  spreadsheet separates them with semicolons, the import does not find the columns.
- ExifTool imports an exported column `MWG:Keywords` only with its MWG module (`-use MWG`).
- A keyword with a semicolon is exported as it is. An import then makes two keywords of it, as with
  the `-sep ;` of FastPhotoTagger.
- The rename shows the new names when you open its form and when you click "Read the dates again".
  If a file takes a new name in the meantime, FastTagger does not rename that photo, and the list
  tells why.

### Slideshow

- Space, or "Slideshow" in the menu, shows the selected photos on the full screen. A caption shows
  the fields of the slideshow settings, also staged values. Video, audio, motion photos and the
  pages of a TIFF are not shown.
- "Export Slideshow…" is in the menu, not on the Settings page. It makes a new folder and writes
  `0000.jpg`, `0001.jpg` and on, never over a file. A photo that FastTagger cannot read is not
  exported, and the notice names it. The slides have the size of the screen. They are JPEG files of
  quality 90 without metadata. You can stop the export. If you close the window during the export,
  the last slide can be incomplete.
- "Import Settings…" imports the slideshow settings of FastPhotoTagger. A tag that no field has,
  and a number outside the limits of FastTagger, show as not used.

### File commands

- You start the file commands with a right click on a photo, with Shift-F10, F2 and Delete
  (Command-Backspace on a Mac). Nothing starts while a write runs. A question comes before each
  command. Esc or a click next to the question cancels it. "Stop" starts no further photo.
- FastTagger does not rename or make folders.
- A photo with an XMP sidecar is not renamed or moved. No photo gets a name that would make a
  sidecar its own. A copy or a delete leaves the sidecar where it is. A link, or a file with more
  than one name, is not renamed, moved or deleted. FastTagger refuses a name under which it keeps
  pending changes or retained originals of another photo.
- A move to another disk is refused if that disk cannot keep all attributes of the photo: the
  owning account, permissions, access list and named streams. An example is a move from NTFS to
  exFAT or to a share.
  Copy the photo there and delete it here. A move is also refused if a Windows replace left the
  earlier version next to the photo.
- A move between two disks copies the photo, then removes it. Only between these two steps is the
  photo in both places. An interruption there leaves both. FastTagger tells this at the next start
  and removes neither. A move on one disk is one rename.
- A deleted photo leaves its retained originals where they are (page **Retained Originals**). On
  Windows, the recycle bin does not take photos from a share and from most USB sticks: they stay. On
  Linux, the time of deletion in the trash is in UTC. A photo with a replaced version next to it
  (exFAT, shares) is not deleted while that version is there.
- You can drag photos out of the window on Windows and macOS. A move of more than 8 points drags all
  selected photos. On Linux, use the clipboard: neither egui nor winit can drag out of a window
  there. On macOS, the drag does not start if the system sent another event since the last move of
  the mouse. The status line then tells this.
- "Show in folder" marks the photos on Windows (the shell) and on macOS (the Finder). On Linux, it
  asks the file manager over D-Bus (`ShowItems`) with the focused photo only, because GNOME Files
  opens one window for each photo. If no file manager answers in 5 seconds, FastTagger opens the
  folder with `xdg-open`, without a mark.
- "Open with the default program" uses `ShellExecuteW` on Windows, `open` on macOS and `xdg-open` on
  Linux.
- The Information box shows the date of the file in the time zone of the system, with its name. The
  date taken is the date of the photo, with the time zone that the photo gives. The pixels are the
  pixels of the picture as it is shown, after the turn. The stored size is next to them if it is
  different.

## Without usable OpenGL

FastTagger draws its window with OpenGL 2.0 (or OpenGL ES 2.0).

- **Windows.** If OpenGL cannot draw the window, FastTagger uses DirectX 12. If there is no driver
  for a graphics card, Windows draws in software. This occurs on a remote desktop and in a virtual
  machine. A window that OpenGL opened never changes to DirectX 12. If neither can draw the window,
  the message gives both reasons.
- **macOS and Linux.** Without OpenGL, the window does not open, and a message tells why. These
  builds do not contain DirectX 12.
- **About FastTagger** shows which one draws the window. On Windows, the same line goes to the
  standard error stream. With DirectX 12, it also tells why OpenGL was not used.
- `--version` and `--selftest` need no window.

Measured in a Windows 11 virtual machine with the Microsoft Basic Display Adapter, at the console and
over a remote desktop (FreeRDP), with release builds:

| Build | Result |
|---|---|
| OpenGL only | The window does not open. A message box tells why. |
| OpenGL, then DirectX 12 (the release) | The window opens, drawn by DirectX 12 in software (`d3d10warp.dll`). Thumbnails, typing, Change and close work. When you close the window, the program ends with status 0. |
| The same, with the OpenGL of Mesa (llvmpipe) next to the program | The window opens with OpenGL, and About FastTagger tells this. |

With DirectX 12 in software, the working set was 61 to 77 MB. FastTagger calculates nothing while
nothing occurs. Ten seconds of continuous scrolling with the wheel used 8 to 12 seconds of processor
time at the console (4 virtual processors), and 2 to 5 seconds over the remote desktop. The window
continued to respond.

Typing in that window worked in both sessions for these characters:

- é, Å and ñ as characters, and a decomposed é,
- a Chinese character,
- the dead keys of the US-International, German and French layouts,
- the Norwegian keys for æ, ø and å.

Two things did not work:

- At the console, the first dead key after the first change of the keyboard layout in a process was
  lost (' and e gave e). The next six times gave é. This did not occur over the remote desktop. The
  cause is not known.
- A character outside the 16-bit range (an emoji) that a program types with `SendInput` did not
  arrive. The emoji panel of Windows was not tried.

Not tried: a graphics card whose driver is too old for OpenGL 2.0, a computer that is not virtual,
the remote desktop client of Microsoft, macOS.
