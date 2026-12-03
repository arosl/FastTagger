# Install FastTagger

The packages and the downloads are on the release page. You can also build FastTagger from source
(see [Build from source](../README.md#build-from-source)).

## macOS

FastTagger runs on Macs with Apple silicon. It does not run on Intel Macs.

Install it with [Homebrew](https://brew.sh). The repository is its own tap:

```sh
brew tap arosl/fasttagger https://github.com/arosl/FastTagger
brew trust --tap arosl/fasttagger
brew install --cask fasttagger
```

The cask puts **FastTagger.app** in /Applications. Spotlight, Launchpad and the Dock find it there.

To update, then quit FastTagger and start it again:

```sh
brew update && brew upgrade --cask fasttagger
```

To remove:

```sh
brew uninstall --cask fasttagger
```

To remove, with the data folder and the settings:

```sh
brew uninstall --zap --cask fasttagger
```

You can also download `FastTagger-<version>-macos.zip` from the release, unpack it, and move
FastTagger.app to /Applications.

**The first start.** FastTagger is not notarized by Apple yet. Thus macOS blocks the first start.
Do these steps one time:

1. Open FastTagger. macOS refuses to open it.
2. Open System Settings, then Privacy & Security.
3. Click **Open Anyway** next to FastTagger.
4. Confirm with Touch ID or your password.

After this, FastTagger opens as all other apps do.

## Windows

FastTagger runs on Windows x64. Install it with [Scoop](https://scoop.sh):

```powershell
scoop bucket add fasttagger https://github.com/arosl/FastTagger
scoop install fasttagger
```

Scoop adds FastTagger to the Start menu (Scoop Apps). To update:

```powershell
scoop update fasttagger
```

To remove:

```powershell
scoop uninstall fasttagger
```

If Scoop says `Can't shim 'fasttagger.exe': File doesn't exist`, your Windows does not follow the
folder links of Scoop. Type `scoop config no_junction true`, then install again.

Or install it with winget, when the package is in the winget community repository:

```powershell
winget install arosl.FastTagger
```

To update:

```powershell
winget upgrade arosl.FastTagger
```

To remove:

```powershell
winget uninstall arosl.FastTagger
```

winget installs the command `fasttagger`. It adds no Start menu entry.

Or download `fasttagger-<version>-windows-x64.zip` from the release. Unpack it and start
`fasttagger.exe`.

## Linux and macOS with Nix

With [Nix](https://nixos.org/download/) (flakes on), the flake of the repository builds FastTagger
from source. The first line names the repository:

```sh
FASTTAGGER=git+https://github.com/arosl/FastTagger   # the repository

nix run "$FASTTAGGER"                                   # start FastTagger without an install
nix run "$FASTTAGGER" -- /path/to/photos                # start it on a folder
nix profile add "$FASTTAGGER"                           # install it (older Nix: nix profile install)
nix profile upgrade FastTagger                          # update it
nix profile remove FastTagger                           # remove it
```

To install a release, add its tag: `"$FASTTAGGER?ref=v0.1.0"`. On NixOS, or with home-manager, use
the same address as the flake input `inputs.fasttagger.url`. Then add
`inputs.fasttagger.packages.${pkgs.system}.default` to `environment.systemPackages` or to
`home.packages`.

**Linux.** FastTagger is in the launcher (GNOME, KDE and others), with its icon. On a distribution
other than NixOS, the icon shows after you log in again. On NixOS, the system's graphics driver draws
the window. On other distributions, the Mesa driver of the flake draws it: with Intel and AMD
graphics, or in software. The NVIDIA driver is not used there.

**macOS.** The package holds **FastTagger.app** and the command `fasttagger`. The app is in one of
these places:

- with nix-darwin (`environment.systemPackages`): `/Applications/Nix Apps`
- with home-manager (`home.packages`): `~/Applications/Home Manager Apps`
- with `nix profile add`: `~/.nix-profile/Applications`

Spotlight and Launchpad do not show an app that is a link into the Nix store. home-manager's
`targets.darwin.copyApps` copies the app, and Spotlight finds the copy. With `nix profile add`, copy
the app yourself, and do this again after each upgrade:

```sh
cp -R ~/.nix-profile/Applications/FastTagger.app ~/Applications/
```
