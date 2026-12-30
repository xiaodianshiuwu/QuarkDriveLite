cask "quark-drive-lite" do
  version "1.6.0-beta.4"

  on_arm do
    sha256 "35ebdfec090d741de933d605c6d15914555b9d26ec112856d06830adeec40adc"

    url "https://github.com/xiaodianshiuwu/QuarkDriveLite/releases/download/v#{version}/QuarkDriveLite-#{version}-macOS-arm64.dmg"
  end
  on_intel do
    sha256 "6ee4454ff7f11a9351882b99b31b928c1c593953207347ce776ef807176d938a"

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
