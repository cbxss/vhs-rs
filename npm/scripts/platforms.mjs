// Every platform with a prebuilt binary, mapped to its Rust target. verify.yml
// builds one artifact per entry.
export const targets = {
  "linux-x64": "x86_64-unknown-linux-musl",
  "linux-arm64": "aarch64-unknown-linux-musl",
  "darwin-arm64": "aarch64-apple-darwin",
  "darwin-x64": "x86_64-apple-darwin",
};
export const platforms = Object.keys(targets);
// Publication order: the SDK's exact pins must already exist.
export const packages = [
  ...platforms.map((platform) => `@cbxss/vhs-rs-${platform}`),
  "@cbxss/vhs-rs",
];
export const licenses = ["OFL.txt", "EMOJI-OFL.txt", "SYMBOLS-LICENSE.txt"];
