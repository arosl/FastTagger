# FastTagger

FastTagger is a fast desktop app to tag photos. Use it to add keywords, a caption and a title to the
metadata of your photos. It runs on Windows, on macOS (Apple silicon) and on Linux.

- **One download.** FastTagger is one program. You do not install Java, ExifTool or other programs.
- **Safe writes.** FastTagger writes each photo in a transaction. It writes the new photo to a new
  file, reads it again and verifies it. Only then does the new file replace the photo. A write that
  fails or stops leaves the photo as it was.
- **Fast with large folders.** FastTagger shows folders of 10,000 photos and keyword lists of
  thousands of keywords.

FastTagger was inspired by FastPhotoTagger. It works the way that FastPhotoTagger users know: the
keyword lists, the shortcuts, the Fast Tagger and the settings file. FastTagger is a separate
project. It has no affiliation with FastPhotoTagger.

## What it looks like

The folder of photos on the left, and the preview and the keyword lists on the right. Tick a
keyword to give it to the selected photos.

![A folder of eight photos, with the preview and the keyword lists of the selected photo](docs/showcase/browse-dark.png)

A larger view of one photo, next to its keywords:

![One photo shown large, with its keywords and the keyword lists beside it](docs/showcase/larger-beside-light.png)

Write the changes to all selected photos at one time. A check mark shows each photo that was written:

![Eight selected photos with a check mark on each, after the write](docs/showcase/written-dark.png)

See [Screenshots](docs/SCREENSHOTS.md) for more: tick, stage, the pending changes,
the menus, and the light look.

## Install

You can also [build FastTagger from source](#build-from-source).

### macOS (Apple silicon), with Homebrew

```sh
brew tap arosl/fasttagger https://github.com/arosl/FastTagger
brew trust --tap arosl/fasttagger
brew install --cask fasttagger
```

To update:

```sh
brew update && brew upgrade --cask fasttagger
```

After an update, quit FastTagger and start it again.

### Windows x64, with Scoop

```powershell
scoop bucket add fasttagger https://github.com/arosl/FastTagger
scoop install fasttagger
```

To update:

```powershell
scoop update fasttagger
```

Or install it with winget, when the package is in the winget community repository:

```powershell
winget install arosl.FastTagger
```

### Download

Download the zip file for macOS or Windows from the
[latest release](https://github.com/arosl/FastTagger/releases/latest). See [Install](docs/INSTALL.md)
for the first start on macOS and for removal.

### Linux and macOS, with Nix

See [Linux and macOS with Nix](docs/INSTALL.md#linux-and-macos-with-nix).

## Use FastTagger

### Open a folder

Start FastTagger. Click the folder button at the top left, then **Open Image Folder…**. FastTagger
shows the JPEG, PNG and HEIC photos of the folder. The same button has the recent folders and the
subfolders.

To open more than one folder, click the **Several Folders** button next to the folder button. Tick
the folders in the tree, also folders on different drives, then click **Open these folders**.
FastTagger shows their photos together. A ticked folder does not tick its subfolders. You can also
select folders that are next to each other in the dialog of **Open Image Folder…**.

You can also give a folder when you start FastTagger: `fasttagger /path/to/photos`.

### Select photos

Click a photo to select it. Use the arrow keys, Page Up, Page Down, Home and End to go to another
photo. Hold Shift to select all photos on the way. Ctrl-A selects all photos. The slider at the
bottom right changes the size of the photos.

### Add keywords

The keyword panel on the right shows:

- the keywords of the selected photos,
- the keywords that you used last,
- the tree of your keyword lists.

To add a keyword list, open the menu and click **Add a Keyword List…**. A keyword list is a text
file. FastTagger reads the same keyword lists as FastPhotoTagger.

To add keywords:

1. Select the photos.
2. Tick the keywords in the tree. To find a keyword, press Ctrl-F and type a part of it.
3. Type a keyword that is not in a list after the `+`.
4. Click **Change**, or press Ctrl-S.

A keyword that only some of the selected photos have shows a dash. Click it one time to give it to
all photos. Click it again to remove it from all photos. Click it a third time to keep it as it was.

The **Fast Tagger** (Ctrl-T) shows one photo at a time, large, with an entry for its keywords. Type
the keywords and press Enter. FastTagger stages them and shows the next photo. Press Esc to stop.

Caption, title and the other fields are below the keyword panel. Add more fields in the Settings
(Ctrl-,).

### Stage, then write

**Change stages the keywords. It does not change the photo.** A staged photo shows an amber pencil.
FastTagger keeps the staged changes when you close it.

The amber button at the top shows the pending changes: what is staged, and what a write will do. To
write the changes into the photos, click **Write Changed Metadata**. A written photo shows a green
check. A photo that FastTagger did not write shows a red mark. **Result per photo** in the menu
tells why.

### Restore a photo

Each write makes a copy of the photo before it replaces the photo. When the write is complete,
FastTagger removes the copy. Thus a complete write leaves nothing next to the photos.

To keep these copies, tick **Keep a copy of each original after a write** in **Settings**, on the
tab **Writing**. This setting is off by default. It is mainly for checking the writes. With it on,
FastTagger keeps the copies in the folder `.fasttagger/originals`, next to the photos, and the menu
has two commands that restore them:

- **Restore last write** restores the selected photo as it was before its last write.
- **Restore batch…** restores all photos of one write.

**Retained Originals** in the menu shows the copies that are kept. You can remove them there.

### More

- **View All Metadata** (Ctrl-I) shows all the metadata of the selected photos.
- **Search Metadata** (Ctrl-Shift-F) searches the folders that you name in the Settings. Click
  **Update Index** to read them first.
- **Sort and Thumbnails…** sorts the photos by name, date or a field. It also shows fields below
  the photos.
- **Inspect Metadata** and **Compare Metadata** show the fields of the selected photos as a table.
- The **MultiTagger** shows keyword lists next to the photos, with boxes to tick.
- The **Command Builder** (Ctrl-E) has forms for frequent tasks. Use them to copy the keywords of a
  reference photo, or to rename photos by the date taken. Other forms export to a CSV file, import
  keywords from a CSV file and validate photos.
- The **slideshow** (Space) shows the selected photos one after the other.
- A double click on a photo shows it in the whole window. To go back to all the photos, click
  **Back to the photos** at the top left, press Esc, or press the Back button of the mouse. The
  close button of the window closes FastTagger.
- Ctrl-Shift-L and Ctrl-Shift-R turn the selected photos. FastTagger stages the turn, as it does
  for keywords.
- A right click on a photo opens a menu: rename, move, delete, copy the path, show in folder.
- **Appearance** in the menu sets the light or the dark look.
- **About FastTagger** shows the version, the licences and the self-test.

### Settings from FastPhotoTagger

Use **Import Settings…** in the menu to import the file that FastPhotoTagger's "Export Settings"
writes. FastTagger imports the fields, the keyword lists and the abbreviations. It shows what will
change. It changes nothing until you click **Confirm and apply**.

**Export Settings…** writes the same format. Use it to share your settings. **Keep Settings Next to
the Program** keeps the settings in a file next to the program, for example on a USB stick.

[docs/COMPATIBILITY.md](docs/COMPATIBILITY.md) tells where FastTagger and FastPhotoTagger are
different.

### Keyboard shortcuts

On a Mac, use the Command key in place of Ctrl. F1 shows all shortcuts in the window.

| Keys | Command |
|---|---|
| F1 | The list of shortcuts |
| Ctrl-S | Stage what is ticked or typed |
| Ctrl-T | Fast Tagger |
| Ctrl-O | The larger photo next to the keywords |
| Ctrl-F | Search the keyword lists |
| Ctrl-Shift-F | Search Metadata |
| Ctrl-I | View All Metadata |
| Ctrl-E | Command Builder |
| Ctrl-, | Settings |
| Ctrl-A | Select all photos |
| Ctrl-Shift-C | Copy the keywords of the photo |
| Ctrl-Shift-V | Paste keywords on the selected photos (staged) |
| Ctrl-Shift-L, Ctrl-Shift-R | Turn the selected photos left or right (staged) |
| Space | Slideshow of the selected photos |
| F2 | Rename |
| Delete (on a Mac: Cmd-Backspace) | Move the selected photos to the trash, after a question |
| Ctrl-R | Show in folder |
| Esc | Return to the photos |

## Supported photos and places

FastTagger reads and writes these photos:

| Format | FastTagger writes |
|---|---|
| JPEG | XMP and IPTC |
| PNG | XMP and IPTC |
| HEIC | XMP |

FastTagger also reads EXIF. To turn a JPEG or a PNG, it changes the EXIF orientation. To turn a
HEIC, it changes the rotation of the picture in the HEIC file.

FastTagger shows the HEIC photos with the decoder of the system. On Windows, install the **HEIF
Image Extensions** and the **HEVC Video Extensions** from the Microsoft Store. Without them, the cell
of a HEIC photo tells which one is missing. On Linux, FastTagger shows no picture of a HEIC photo,
but it reads and writes its metadata.

FastTagger writes photos on local disks, on external drives and on network shares. Before it
writes, FastTagger checks the folder: it must allow a safe replace of the photo. If the folder does
not allow it, FastTagger does not write there, and tells why. You can still browse and read the
photos.

FastTagger does not write a photo that it does not understand, for example a damaged file. It tells
why.

## Where FastTagger keeps its data

FastTagger keeps its settings, the staged changes and the journal of its writes in this folder:

| System | Folder |
|---|---|
| Windows | `%LOCALAPPDATA%\FastTagger` |
| macOS | `~/Library/Application Support/FastTagger` |
| Linux | `~/.local/share/fasttagger` (or `$XDG_DATA_HOME/fasttagger`) |

An update or an uninstall does not remove this folder. When the setting **Keep a copy of each
original after a write** is on, the copies are not in it: they are in `.fasttagger/originals` next to
the photos.

## Command line

```sh
fasttagger                       # open the window
fasttagger /path/to/photos       # open the window on a folder
fasttagger --selftest            # check the data folder and one write, then stop
fasttagger --help                # all options and commands
```

`--selftest` does not touch a photo. It writes a test picture, verifies it, and prints one line for
each check. The last line is `SELFTEST PASS` or `SELFTEST FAIL`. `--data-dir DIR` keeps the data in
`DIR`.

Scripts and AI agents can use FastTagger too:

- `fasttagger COMMAND` reads photos, stages keywords, writes the pending changes and restores
  photos. Each command prints JSON. `fasttagger --help` lists the commands.
- `fasttagger mcp --folder DIR` starts an MCP server on the standard input and output.

What a script or an agent stages waits in the pending changes. The pending changes show who staged
it. The MCP server uses only the folders that you give it. A script or an agent can change and import
the settings and update the search index. It cannot remove retained originals, and it cannot turn off
the setting **Keep a copy of each original after a write**.

The window needs OpenGL 2.0 (or OpenGL ES 2.0). On Windows without OpenGL, for example on a remote
desktop, FastTagger uses DirectX 12. On macOS and Linux without OpenGL, the window does not open and
a message tells why.

## Build from source

You need Rust and a C compiler. `rust-toolchain.toml` selects the Rust version. SQLite is built
into FastTagger.

```sh
cargo build --release -p fasttagger
```

The result is `target/release/fasttagger` (`fasttagger.exe` on Windows). It is the full program. It
needs no other files.

**Always use `--release`.** The release profile in `Cargo.toml` makes a small program: it is
optimised for size, uses whole-program optimisation and one code unit, removes the symbols, and
aborts on a panic. Only the picture, hashing and drawing crates stay at full speed. A build without
`--release` is a debug build. It is much larger and slower, and is for development only. If you
change the release profile, the size of the program changes.

**The size.** A release build is about 15 MB on Linux x86_64 and about 14 MB for Windows x64
(measured with the `x86_64-pc-windows-gnu` target).

**What a build needs.** You need Rust and a C compiler, because SQLite is compiled in. On Windows,
use one of two targets:

- `x86_64-pc-windows-gnu` with MinGW-w64. This needs no Visual C++. The tests build for Windows in
  this way.
- `x86_64-pc-windows-msvc`, which the release workflow uses. This needs the free Build Tools for
  Visual Studio on the computer that builds.

**What the finished program needs: nothing.** The msvc build links the C runtime into
`fasttagger.exe` (`crt-static` in `.cargo/config.toml`). Thus users do not install the Visual C++
runtime. Do not set a `RUSTFLAGS` variable for a release build: it replaces this setting.
`tools/make_windows_zip.py` refuses a program that needs the runtime. To check one program, run
`python3 -I tools/make_windows_zip.py --check-only --binary <fasttagger.exe>`.

To make a release and the packages, read [docs/PUBLISH.md](docs/PUBLISH.md).

```sh
cargo run -p fasttagger -- /path/to/photos      # build and start the window on a folder
cargo run -p fasttagger-core --example demo     # tag generated photos without a window
```

The demo makes four photos in a temporary folder. It stages and writes keywords, reads them again
and restores one photo. It ends with `DEMO PASS`.

### Test

```sh
cargo test --workspace
```

The tests make their own photos. Some tests compare FastTagger with ExifTool. ExifTool is not part of
FastTagger. To run these tests, download a fixed version of ExifTool and Perl first (this needs
`bash`, `curl`, `tar` and `jq`):

```sh
tools/fetch_runtime.sh
```

Without it, these tests print `NOT_RUN`, and all other tests run. `cargo deny check` checks the
licences and the advisories of the dependencies.

## Licence

FastTagger is under the MIT licence: see [LICENSE](LICENSE). The licences of the software in
FastTagger are in [THIRD_PARTY_LICENSES](THIRD_PARTY_LICENSES).
