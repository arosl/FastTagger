# Written by tools/package_brew.sh (SPEC.md §18.2): change that script, not this file.
cask "fasttagger" do
  version "0.1.0"
  sha256 "e5e74fdc174fb1843320d6790a143a48c224c7659f4d21a926a77cc42f43f04a"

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
