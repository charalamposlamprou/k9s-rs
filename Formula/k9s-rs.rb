class K9sRs < Formula
  desc "A fast, keyboard-driven terminal UI for Kubernetes"
  homepage "https://github.com/charalamposlamprou/k9s-rs"
  version "0.8.21"
  if OS.mac?
    if Hardware::CPU.arm?
      url "https://github.com/charalamposlamprou/k9s-rs/releases/download/v0.8.21/k9s-rs-aarch64-apple-darwin.tar.xz"
      sha256 "1909a85782926772d963f2b27f9a92acaa9ae2ed38475e81f2bcc3abb397218a"
    end
    if Hardware::CPU.intel?
      url "https://github.com/charalamposlamprou/k9s-rs/releases/download/v0.8.21/k9s-rs-x86_64-apple-darwin.tar.xz"
      sha256 "1fbea5a271468003a96839ecd6dafa9d1118a7df92daf7c5c09b815be0102e92"
    end
  end
  if OS.linux?
    if Hardware::CPU.arm?
      url "https://github.com/charalamposlamprou/k9s-rs/releases/download/v0.8.21/k9s-rs-aarch64-unknown-linux-musl.tar.xz"
      sha256 "2552e2e1e7c4f2a01548952e83208ae8157082a37bf654207170c259dd4a1899"
    end
    if Hardware::CPU.intel?
      url "https://github.com/charalamposlamprou/k9s-rs/releases/download/v0.8.21/k9s-rs-x86_64-unknown-linux-gnu.tar.xz"
      sha256 "4abf41a17035580fdd94485789a82a61ddf81749b552133e9bdd5e2cd3fb6855"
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
