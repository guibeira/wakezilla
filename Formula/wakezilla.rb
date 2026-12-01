class Wakezilla < Formula
  desc "Wake-on-LAN proxy server written in Rust"
  homepage "https://github.com/guibeira/wakezilla"
  version "0.2.16"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/guibeira/wakezilla/releases/download/v0.2.16/wakezilla-0.2.16-aarch64-apple-darwin.tar.gz"
      sha256 "b6bb3d72b9fcad318ed724641bfcd48e6e0cbadbc84854095f82cda824d0d722"
    else
      url "https://github.com/guibeira/wakezilla/releases/download/v0.2.16/wakezilla-0.2.16-x86_64-apple-darwin.tar.gz"
      sha256 "f48fe2b61441cb0701f01d7eb5ea98675875863e3607be9e7f75815123dc2001"
    end
  end

  on_linux do
    if Hardware::CPU.arm?
      url "https://github.com/guibeira/wakezilla/releases/download/v0.2.16/wakezilla-0.2.16-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "58e15caddffd9020158ae3fd2463e3e3c3e18e5537d0e76e7555a0c1d0b54301"
    else
      url "https://github.com/guibeira/wakezilla/releases/download/v0.2.16/wakezilla-0.2.16-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "fda5d7cd6f7d811a051e5c8f93c42daca5107efe0dfd39074bc5f91081e94c78"
    end
  end

  def install
    bin.install "wakezilla"
  end
end
