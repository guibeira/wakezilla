class Wakezilla < Formula
  desc "Wake-on-LAN proxy server written in Rust"
  homepage "https://github.com/guibeira/wakezilla"
  version "0.2.15"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/guibeira/wakezilla/releases/download/v0.2.15/wakezilla-0.2.15-aarch64-apple-darwin.tar.gz"
      sha256 "cd577fb002e2c93b2ae32e55f554914de1aa5031436e9f1eefed17e972cf60d6"
    else
      url "https://github.com/guibeira/wakezilla/releases/download/v0.2.15/wakezilla-0.2.15-x86_64-apple-darwin.tar.gz"
      sha256 "cf556c0478e66c8ce3adb82168f41be3f1354d0aae8130b9613e2209c1cd921f"
    end
  end

  on_linux do
    if Hardware::CPU.arm?
      url "https://github.com/guibeira/wakezilla/releases/download/v0.2.15/wakezilla-0.2.15-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "62ae97af941945969832b51371b4ea1013fb88a759c17f8e8be4f753ca1efe7f"
    else
      url "https://github.com/guibeira/wakezilla/releases/download/v0.2.15/wakezilla-0.2.15-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "957228cf5bc9d0f616240d7a003fee1499b0a2925a4d0f25467064037dc4af99"
    end
  end

  def install
    bin.install "wakezilla"
  end
end
