# Written by tools/package_brew.sh (SPEC.md §18.2): change that script, not this file.
cask "fasttagger" do
  version "0.1.1"
  sha256 "bcbc5f21f8cf5e7df7a39766c0cd31d88f2ccc5ee6773e0ecc5a2633272f00f4"

  url "https://github.com/arosl/FastTagger/releases/download/v#{version}/FastTagger-#{version}-macos.zip"
  name "FastTagger"
  desc "Desktop app to tag photos with keywords, captions and titles"
  homepage "https://github.com/arosl/FastTagger"

  livecheck do
    url :url
    strategy :github_latest
  end

  depends_on arch: :arm64
  depends_on :macos

  app "FastTagger.app"

  zap trash: [
    "~/Library/Application Support/FastTagger",
    "~/Library/Preferences/io.github.arosl.fasttagger.plist",
    "~/Library/Saved Application State/io.github.arosl.fasttagger.savedState",
  ]

  caveats <<~EOS
    FastTagger is not notarized by Apple yet. Thus macOS blocks the first start.
    Do these steps one time:
      1. Open FastTagger. macOS refuses to open it.
      2. Open System Settings > Privacy & Security.
      3. Click "Open Anyway" next to FastTagger.
      4. Confirm with Touch ID or your password.
  EOS
end
