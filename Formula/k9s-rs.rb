class K9sRs < Formula
  desc "A fast, keyboard-driven terminal UI for Kubernetes"
  homepage "https://github.com/charalamposlamprou/k9s-rs"
  version "0.4.13"
  if OS.mac?
    if Hardware::CPU.arm?
      url "https://github.com/charalamposlamprou/k9s-rs/releases/download/v0.4.13/k9s-rs-aarch64-apple-darwin.tar.xz"
      sha256 "0a70885d0c4e6d63e3fe2793ede9c6bae49c6924c9197e8240df1ba65297567a"
    end
    if Hardware::CPU.intel?
      url "https://github.com/charalamposlamprou/k9s-rs/releases/download/v0.4.13/k9s-rs-x86_64-apple-darwin.tar.xz"
      sha256 "6622e9c6db8190c7df10ff5aef393ffe3af492f802d3fe1358a852a6c5b6e6f4"
    end
  end
  if OS.linux?
    if Hardware::CPU.arm?
      url "https://github.com/charalamposlamprou/k9s-rs/releases/download/v0.4.13/k9s-rs-aarch64-unknown-linux-musl.tar.xz"
      sha256 "4893eb2e9d084ee3f06c2cace03924c257a7439f2cdb0740dda30d0ac9c14bc6"
    end
    if Hardware::CPU.intel?
      url "https://github.com/charalamposlamprou/k9s-rs/releases/download/v0.4.13/k9s-rs-x86_64-unknown-linux-gnu.tar.xz"
      sha256 "bfaab87511041c60a57a14106df63f1000035a1c902ac00722e5f5320046e5d6"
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
