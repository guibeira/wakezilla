class Wakezilla < Formula
  desc "Wake-on-LAN proxy server written in Rust"
  homepage "https://github.com/guibeira/wakezilla"
  version "0.2.17"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/guibeira/wakezilla/releases/download/v0.2.17/wakezilla-0.2.17-aarch64-apple-darwin.tar.gz"
      sha256 "dac625a10164ae717256bbed6223c697f8bc4cfa051881dcf7f83fc07e014180"
    else
      url "https://github.com/guibeira/wakezilla/releases/download/v0.2.17/wakezilla-0.2.17-x86_64-apple-darwin.tar.gz"
      sha256 "698d8c4614073af004c79f9433076a7a2b5eb52538e150d00e3e5dfcef4c1bd3"
    end
  end

  on_linux do
    if Hardware::CPU.arm?
      url "https://github.com/guibeira/wakezilla/releases/download/v0.2.17/wakezilla-0.2.17-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "3beba22355f11b999ac965d8c1dc0ee8881b30b9f0145ca470c6ecc14be94876"
    else
      url "https://github.com/guibeira/wakezilla/releases/download/v0.2.17/wakezilla-0.2.17-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "6f60c0c99918e818672ad833366959896318d10e3991cd013905a45fdd51570d"
    end
  end

  def install
    bin.install "wakezilla"
  end
end
