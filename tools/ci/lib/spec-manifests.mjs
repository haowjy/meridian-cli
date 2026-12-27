import { readdirSync, readFileSync } from "node:fs";
import path from "node:path";

/**
 * Every `specs/<name>.spec.json`. It names its models relative to itself, and its targets' files relative
 * to the repository; both come back relative to the repository.
 */
export function discoverSpecs(rootDir) {
  const directory = path.join(rootDir, "specs");
  return readdirSync(directory)
    .filter((file) => file.endsWith(".spec.json"))
    .sort()
    .map((file) => {
      const manifest = JSON.parse(readFileSync(path.join(directory, file), "utf8"));
      const fromRoot = (model) => path.posix.join("specs", model);
      return {
        ...manifest,
        name: path.basename(file, ".spec.json"),
        manifestPath: `specs/${file}`,
        spec: fromRoot(manifest.spec),
        extraSpecs: (manifest.extraSpecs ?? []).map(fromRoot),
        tests: manifest.tests && { ...manifest.tests, spec: fromRoot(manifest.tests.spec) },
      };
    });
}
