class K9sRs < Formula
  desc "A fast, keyboard-driven terminal UI for Kubernetes"
  homepage "https://github.com/charalamposlamprou/k9s-rs"
  version "0.7.0"
  if OS.mac?
    if Hardware::CPU.arm?
      url "https://github.com/charalamposlamprou/k9s-rs/releases/download/v0.7.0/k9s-rs-aarch64-apple-darwin.tar.xz"
      sha256 "49bf7c88fdde8c86c68153f331f7d2ddfc4b1092da86ed57b11295e625a95340"
    end
    if Hardware::CPU.intel?
      url "https://github.com/charalamposlamprou/k9s-rs/releases/download/v0.7.0/k9s-rs-x86_64-apple-darwin.tar.xz"
      sha256 "ceb786ca0e3259cfe29bf2b3ef73c31c77b9b110c367189d22a08744722f1ab8"
    end
  end
  if OS.linux?
    if Hardware::CPU.arm?
      url "https://github.com/charalamposlamprou/k9s-rs/releases/download/v0.7.0/k9s-rs-aarch64-unknown-linux-musl.tar.xz"
      sha256 "ec7697ece60558ad9e4c5024c9dd8f48bab7e1a5e34b9643eb39c277d31ae4ad"
    end
    if Hardware::CPU.intel?
      url "https://github.com/charalamposlamprou/k9s-rs/releases/download/v0.7.0/k9s-rs-x86_64-unknown-linux-gnu.tar.xz"
      sha256 "fcf040804eb10ff4012d3f828ec8a560dfd6bb4cc2540c75586b04e2321788f3"
    end
  end
  license "MIT"

  BINARY_ALIASES = {
    "aarch64-apple-darwin":               {},
    "aarch64-unknown-linux-gnu":          {},
    "aarch64-unknown-linux-musl-dynamic": {},
    "aarch64-unknown-linux-musl-static":  {},
    "x86_64-apple-darwin":                {},
    "x86_64-unknown-linux-gnu":           {},
    "x86_64-unknown-linux-musl-dynamic":  {},
    "x86_64-unknown-linux-musl-static":   {},
  }.freeze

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
