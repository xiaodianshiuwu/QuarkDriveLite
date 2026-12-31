cask "quark-drive-lite" do
  version "1.6.0-beta.6"

  on_arm do
    sha256 "ec61e9183c9f01858fdcacfa8066ea17d5a5a0696d9e776596c281b7044bf508"

    url "https://github.com/xiaodianshiuwu/QuarkDriveLite/releases/download/v#{version}/QuarkDriveLite-#{version}-macOS-arm64.dmg"
  end
  on_intel do
    sha256 "a063b76acce70043cafcea249f43ef2b58e17c87394591d07f2ecc6b16c4631a"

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
