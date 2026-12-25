class VhsRs < Formula
  desc "Script, test, and record terminals from .tape files"
  homepage "https://github.com/cbxss/vhs-rs"
  version "0.4.0"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/cbxss/vhs-rs/releases/download/v0.4.0/vhs-rs-aarch64-apple-darwin.tar.gz"
      sha256 "6e3cf37e0c20274c7a66d9ec71d60bb10c66cdbe81a1cb470d7a8eec3be3d5d2"
    end
    on_intel do
      url "https://github.com/cbxss/vhs-rs/releases/download/v0.4.0/vhs-rs-x86_64-apple-darwin.tar.gz"
      sha256 "11157735c3478997a5c193eef1bbbff9f89abeffe56735443aa907011212b118"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/cbxss/vhs-rs/releases/download/v0.4.0/vhs-rs-aarch64-unknown-linux-musl.tar.gz"
      sha256 "766e9cf2941d06cd2443eae07ca1d5865632a7064a54c67eb0057183893bcab1"
    end
    on_intel do
      url "https://github.com/cbxss/vhs-rs/releases/download/v0.4.0/vhs-rs-x86_64-unknown-linux-musl.tar.gz"
      sha256 "9538edb6573d616d377562607326a514dd2409bee2e5b9dd40cd7a497382c219"
    end
  end

  def install
    bin.install "vhs-rs"
  end

  test do
    (testpath/"t.tape").write <<~TAPE
      Type "echo $((6 * 7))"
      Enter
      Wait
      Assert /(?m)^42$/
    TAPE
    system bin/"vhs-rs", "run", "t.tape"
  end
end
