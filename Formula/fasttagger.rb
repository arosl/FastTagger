# Written by tools/package_brew.sh (SPEC.md §18.2): change that script, not this file.
class Fasttagger < Formula
  desc "Desktop app to tag photos with keywords, captions and titles"
  homepage "https://github.com/arosl/FastTagger"
  url "https://github.com/arosl/FastTagger/archive/refs/tags/v0.1.2.tar.gz"
  sha256 "52558ea737681e857f08fd20e0643a24bd3a9fa2d92de5ff637c097d0b49c23f"
  license "MIT"
  head "https://github.com/arosl/FastTagger.git", branch: "main"

  depends_on "rust" => :build

  # On a Mac only Apple silicon (SPEC.md §1.1 Targets): Intel Macs are never supported.
  on_macos do
    depends_on arch: :arm64
  end

  def install
    system "cargo", "install", *std_cargo_args(path: "crates/fasttagger")
    # FastTagger.app, for Spotlight and Launchpad once it is copied into ~/Applications (caveats).
    system "tools/make_app.sh", "--binary", bin/"fasttagger", "--out", prefix if OS.mac?
  end

  def caveats
    return unless OS.mac?

    <<~EOS
      FastTagger.app is in #{opt_prefix}. Launchpad and Spotlight do not show a
      symbolic link. Copy the app into ~/Applications, and do this again after each upgrade:
        ditto #{opt_prefix}/FastTagger.app ~/Applications/FastTagger.app
      The usual install on a Mac is the cask: brew install --cask fasttagger
    EOS
  end

  test do
    assert_match "fasttagger", shell_output("#{bin}/fasttagger --version")
    system bin/"fasttagger", "--selftest", "--data-dir", testpath/"data"
  end
end
