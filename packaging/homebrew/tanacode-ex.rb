# version と sha256 は、tanacode-ex のリリースの公開のあとに、tanacode-ex の .github/workflows/homebrew.yml が書き換えます。手では直しません
cask "tanacode-ex" do
  version "0.0.0"
  sha256 "0000000000000000000000000000000000000000000000000000000000000000"

  url "https://github.com/sny-tanaka/tanacode-ex/releases/download/v#{version}/tanacode-ex-#{version}-mac-arm64.zip"
  name "tanacode-ex"
  desc "各社の AI モデルを、ひとつのチャンネルで協働させるデスクトップアプリ"
  homepage "https://github.com/sny-tanaka/tanacode-ex"

  livecheck do
    url :url
    strategy :github_latest
  end

  depends_on arch: :arm64
  depends_on macos: :ventura

  app "tanacode-ex.app"

  # tanacode-ex.app だけから、ダウンロードの印（quarantine 属性）を外します。-s は、アプリの中のシンボリックリンク自身の印も外すため。
  # Apple の Developer ID で署名・公証しているので、印が残っていても起動はできます。ただ、印があると更新のたびに初回の起動で
  # macOS の確認の窓が出て、アプリの「再起動して更新」もそこで止まるため、外します
  postflight_steps do
    run "/usr/bin/xattr", args: ["-drs", "com.apple.quarantine", "{{appdir}}/tanacode-ex.app"]
  end

  # uninstall quit: は書きません。brew upgrade のときにも働き、作業中のエージェントが途中で切れるためです
  zap trash: [
    "~/Library/Application Support/tanacode-ex",
    "~/Library/Caches/tanacode-ex",
    "~/Library/Preferences/com.sny-tanaka.tanacode-ex.plist",
  ]

  caveats <<~EOS
    ターミナルで更新（brew upgrade）するときは、先に tanacode-ex を終了してください。
    アプリの中の「再起動して更新」なら、作業の区切りを待って入れ替えます。
  EOS
end
