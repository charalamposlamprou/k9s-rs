class K9sRs < Formula
  desc "A fast, keyboard-driven terminal UI for Kubernetes"
  homepage "https://github.com/charalamposlamprou/k9s-rs"
  version "0.7.4"
  if OS.mac?
    if Hardware::CPU.arm?
      url "https://github.com/charalamposlamprou/k9s-rs/releases/download/v0.7.4/k9s-rs-aarch64-apple-darwin.tar.xz"
      sha256 "fbf9ce37338cdc7fbcc88f70009ba42c74dd2c522366a248ec9319505e54f6bd"
    end
    if Hardware::CPU.intel?
      url "https://github.com/charalamposlamprou/k9s-rs/releases/download/v0.7.4/k9s-rs-x86_64-apple-darwin.tar.xz"
      sha256 "05dcbbdeee6197f56c4be081f537859425e0f2eca388c05ad9ddf6ae494907f4"
    end
  end
  if OS.linux?
    if Hardware::CPU.arm?
      url "https://github.com/charalamposlamprou/k9s-rs/releases/download/v0.7.4/k9s-rs-aarch64-unknown-linux-musl.tar.xz"
      sha256 "52ba5dc1665e35c1d0fb22ba5dab8b3202f8e175bf47e0cae4e933ebb044ee5d"
    end
    if Hardware::CPU.intel?
      url "https://github.com/charalamposlamprou/k9s-rs/releases/download/v0.7.4/k9s-rs-x86_64-unknown-linux-gnu.tar.xz"
      sha256 "21e3a9bf797c6d8e225850993da7e6de4a6fdce51d723a6dc3889324e61dff75"
    end
  end
  license "Apache-2.0"

  BINARY_ALIASES = {
    "aarch64-apple-darwin": {},
    "aarch64-unknown-linux-gnu": {},
    "aarch64-unknown-linux-musl-dynamic": {},
    "aarch64-unknown-linux-musl-static": {},
    "x86_64-apple-darwin": {},
    "x86_64-unknown-linux-gnu": {},
    "x86_64-unknown-linux-musl-dynamic": {},
    "x86_64-unknown-linux-musl-static": {}
  }

  def target_triple
    cpu = Hardware::CPU.arm? ? "aarch64" : "x86_64"
    os = OS.mac? ? "apple-darwin" : "unknown-linux-gnu"

    "#{cpu}-#{os}"
  end

  def install_binary_aliases!
    BINARY_ALIASES[target_triple.to_sym].each do |source, dests|
      dests.each do |dest|
        bin.install_symlink bin/source.to_s => dest
      end
    end
  end

  def install
    if OS.mac? && Hardware::CPU.arm?
      bin.install "k9s-rs"
    end
    if OS.mac? && Hardware::CPU.intel?
      bin.install "k9s-rs"
    end
    if OS.linux? && Hardware::CPU.arm?
      bin.install "k9s-rs"
    end
    if OS.linux? && Hardware::CPU.intel?
      bin.install "k9s-rs"
    end

    install_binary_aliases!

    # Homebrew will automatically install these, so we don't need to do that
    doc_files = Dir["README.*", "readme.*", "LICENSE", "LICENSE.*", "CHANGELOG.*"]
    leftover_contents = Dir["*"] - doc_files

    # Install any leftover files in pkgshare; these are probably config or
    # sample files.
    pkgshare.install(*leftover_contents) unless leftover_contents.empty?
  end
end
