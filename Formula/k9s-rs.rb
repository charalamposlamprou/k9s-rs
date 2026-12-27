class K9sRs < Formula
  desc "A fast, keyboard-driven terminal UI for Kubernetes"
  homepage "https://github.com/charalamposlamprou/k9s-rs"
  version "0.8.36"
  if OS.mac?
    if Hardware::CPU.arm?
      url "https://github.com/charalamposlamprou/k9s-rs/releases/download/v0.8.36/k9s-rs-aarch64-apple-darwin.tar.xz"
      sha256 "e365783360e4a68b4be8bd390f7eecfb2024f8491434e985043b6be27f4879d9"
    end
    if Hardware::CPU.intel?
      url "https://github.com/charalamposlamprou/k9s-rs/releases/download/v0.8.36/k9s-rs-x86_64-apple-darwin.tar.xz"
      sha256 "570e857f3653335f1cf106fd38255c0aca3f4cab50c16984634d249f580d51cc"
    end
  end
  if OS.linux?
    if Hardware::CPU.arm?
      url "https://github.com/charalamposlamprou/k9s-rs/releases/download/v0.8.36/k9s-rs-aarch64-unknown-linux-musl.tar.xz"
      sha256 "ca6a4250f90fbaf627af60c356d8f121813b78f9b8580a5b20e01ea573d2660c"
    end
    if Hardware::CPU.intel?
      url "https://github.com/charalamposlamprou/k9s-rs/releases/download/v0.8.36/k9s-rs-x86_64-unknown-linux-gnu.tar.xz"
      sha256 "905a7c8f40e7499f90a94bdea7b090de28ed1d9d461fa1600b15992cd7a4300a"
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
