import { readFile, writeFile } from "node:fs/promises";

const version = process.argv[2]?.replace(/^v/, "");
const semverPattern = /^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$/;

if (!version || !semverPattern.test(version)) {
  throw new Error(`Invalid release version: ${process.argv[2] ?? "<missing>"}`);
}

for (const path of ["package.json", "apps/desktop/package.json", "apps/desktop/src-tauri/tauri.conf.json"]) {
  const currentContent = await readFile(path, "utf8");
  const document = JSON.parse(currentContent);
  document.version = version;
  const nextContent = `${JSON.stringify(document, null, 2)}\n`;
  if (nextContent !== currentContent) {
    await writeFile(path, nextContent);
  }
}

const cargoPath = "apps/desktop/src-tauri/Cargo.toml";
const cargoManifest = await readFile(cargoPath, "utf8");
const cargoVersionPattern =
  /^(\[package\][^\r\n]*(?:\r?\n(?!\[)[^\r\n]*)*\r?\n[ \t]*version[ \t]*=[ \t]*)"[^"]+"/m;

if (!cargoVersionPattern.test(cargoManifest)) {
  throw new Error("Could not find the package version in Cargo.toml");
}

const nextCargoManifest = cargoManifest.replace(
  cargoVersionPattern,
  `$1"${version}"`,
);

if (nextCargoManifest !== cargoManifest) {
  await writeFile(cargoPath, nextCargoManifest);
}
console.log(`Prepared PostGate v${version}`);
