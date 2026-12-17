class Wakezilla < Formula
  desc "Wake-on-LAN proxy server written in Rust"
  homepage "https://github.com/guibeira/wakezilla"
  version "0.2.18"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/guibeira/wakezilla/releases/download/v0.2.18/wakezilla-0.2.18-aarch64-apple-darwin.tar.gz"
      sha256 "98774c4a20595c3c8d397f3650901dab04e7b9dd1b162a3d6d36b162762227fb"
    else
      url "https://github.com/guibeira/wakezilla/releases/download/v0.2.18/wakezilla-0.2.18-x86_64-apple-darwin.tar.gz"
      sha256 "5b9b825af7d30c283e12279ecff7892e1d41b2b894fa7da64e0c3aef65a83379"
    end
  end

  on_linux do
    if Hardware::CPU.arm?
      url "https://github.com/guibeira/wakezilla/releases/download/v0.2.18/wakezilla-0.2.18-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "c6e6d752f27ce2fc7e499d84c26a45dd8e00c092abe7bd084b3c81fa3f3e6b0c"
    else
      url "https://github.com/guibeira/wakezilla/releases/download/v0.2.18/wakezilla-0.2.18-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "16ca46185143f7d9dd8995bbd953dd15506c6d0fd417e5d2081ddbdaae2b4248"
    end
  end

  def install
    bin.install "wakezilla"
  end
end
