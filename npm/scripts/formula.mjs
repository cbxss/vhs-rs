// Prints the Homebrew formula for a published release, using the checksums
// attached to it: node npm/scripts/formula.mjs v0.4.0 > Formula/vhs-rs.rb
import { targets } from "./platforms.mjs";

const tag = process.argv[2];
if (!/^v\d+\.\d+\.\d+$/.test(tag ?? ""))
  throw new Error("Usage: formula.mjs v<major>.<minor>.<patch>");
const base = `https://github.com/cbxss/vhs-rs/releases/download/${tag}`;

async function source(platform) {
  const url = `${base}/vhs-rs-${targets[platform]}.tar.gz`;
  const response = await fetch(`${url}.sha256`);
  if (response.status === 404) return undefined;
  if (!response.ok) throw new Error(`${url}.sha256: HTTP ${response.status}`);
  const sha = (await response.text()).split(/\s/)[0];
  if (!/^[0-9a-f]{64}$/.test(sha)) throw new Error(`Bad checksum for ${url}`);
  return `      url "${url}"\n      sha256 "${sha}"\n`;
}

async function system(name, os) {
  let block = "";
  for (const [cpu, arch] of [
    ["arm", "arm64"],
    ["intel", "x64"],
  ]) {
    const entry = await source(`${os}-${arch}`);
    if (entry) block += `    on_${cpu} do\n${entry}    end\n`;
  }
  if (!block) throw new Error(`${tag} has no ${os} binaries`);
  return `  on_${name} do\n${block}  end\n`;
}

process.stdout.write(`class VhsRs < Formula
  desc "Record terminals as GIFs, screenshots and video, by hand or from tapes"
  homepage "https://github.com/cbxss/vhs-rs"
  version "${tag.slice(1)}"
  license "MIT"

${await system("macos", "darwin")}
${await system("linux", "linux")}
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
`);
