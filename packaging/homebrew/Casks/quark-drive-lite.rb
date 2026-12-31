cask "quark-drive-lite" do
  version "1.6.0-beta.5"

  on_arm do
    sha256 "fb7396d662cd5e1ceba5081794785fb7d4e8fabbc659f01f793bea2d08413e46"

    url "https://github.com/xiaodianshiuwu/QuarkDriveLite/releases/download/v#{version}/QuarkDriveLite-#{version}-macOS-arm64.dmg"
  end
  on_intel do
    sha256 "56a63fe6db75c5ca5df5a343020e79117a51c0290aa4dc3d77aa948598039003"

    url "https://github.com/xiaodianshiuwu/QuarkDriveLite/releases/download/v#{version}/QuarkDriveLite-#{version}-macOS-x64.dmg"
  end

  name "Quark Drive Lite"
  name "夸克网盘极简版"
  desc "Lightweight native Quark Cloud Drive client built with Tauri 2 and Rust"
  homepage "https://github.com/xiaodianshiuwu/QuarkDriveLite"

  livecheck do
    url :url
    strategy :github_releases
  end

  depends_on macos: ">= :big_sur"

  app "QuarkDriveLite.app"

  zap trash: [
    "~/Library/Application Support/cn.quarkdrive.lite.tauri",
    "~/Library/Caches/cn.quarkdrive.lite.tauri",
    "~/Library/Preferences/cn.quarkdrive.lite.tauri.plist",
    "~/Library/WebKit/cn.quarkdrive.lite.tauri",
  ]

  caveats <<~EOS
    Quark Drive Lite is currently distributed without Apple Developer ID signing
    or notarization. If macOS Gatekeeper blocks the first launch, install with:
      brew install --cask --no-quarantine quark-drive-lite
    or remove the quarantine attribute manually after verifying SHA-256 checksums:
      xattr -dr com.apple.quarantine "/Applications/QuarkDriveLite.app"
  EOS
end
