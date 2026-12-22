class VhsRs < Formula
  desc "Script, test, and record terminals without a browser or ffmpeg"
  homepage "https://github.com/cbxss/vhs-rs"
  version "0.3.2"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/cbxss/vhs-rs/releases/download/v0.3.2/vhs-rs-aarch64-apple-darwin.tar.gz"
      sha256 "03baae3f4f8b6740d91f612b8eb98165940cc2e539ac0ecbda704dc9a8fadf1c"
    end
  end

  on_linux do
    on_intel do
      url "https://github.com/cbxss/vhs-rs/releases/download/v0.3.2/vhs-rs-x86_64-unknown-linux-musl.tar.gz"
      sha256 "8310c2102e2b611cd5b6c6f7b4b9f2da57b111cf05fe342e43115ec14dac4bcf"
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
