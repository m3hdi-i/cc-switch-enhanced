import { execFileSync, spawnSync } from "node:child_process";
import {
  existsSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, expect, it } from "vitest";

const action = readFileSync(
  ".github/actions/prepare-tauri-signing-key/action.yml",
  "utf8",
);
const workflow = readFileSync(".github/workflows/release.yml", "utf8");
const directories: string[] = [];

afterEach(() => {
  for (const directory of directories.splice(0)) {
    rmSync(directory, { recursive: true, force: true });
  }
});

function fixture() {
  const directory = mkdtempSync(join(tmpdir(), "release-secrets-"));
  directories.push(directory);
  const envFile = join(directory, "github-env");
  writeFileSync(envFile, "");
  return {
    directory,
    envFile,
    marker: join(directory, "executed"),
    env: { ...process.env, RUNNER_TEMP: directory, GITHUB_ENV: envFile },
  };
}

function runBlock(source: string, name: string, stepIndent: string) {
  const marker = `${stepIndent}- name: ${name}\n`;
  const start = source.indexOf(marker);
  expect(start).toBeGreaterThanOrEqual(0);
  const sibling = `\n${stepIndent}- name:`;
  const next = source.indexOf(sibling, start + marker.length);
  const step = source.slice(start, next === -1 ? undefined : next);
  const keyIndent = `${stepIndent}  `;
  const runMarker = `${keyIndent}run: |\n`;
  const runStart = step.indexOf(runMarker);
  expect(runStart).toBeGreaterThanOrEqual(0);
  const bodyIndent = `${keyIndent}  `;
  return step
    .slice(runStart + runMarker.length)
    .split("\n")
    .map((line) =>
      line.startsWith(bodyIndent) ? line.slice(bodyIndent.length) : line,
    )
    .join("\n");
}

it("keeps shell syntax in the Tauri signing password literal", () => {
  const { directory, envFile, marker, env } = fixture();
  const password = `$(touch '${marker}')`;
  execFileSync(
    "bash",
    ["-c", runBlock(action, "Prepare Tauri signing key", "    ")],
    {
      cwd: directory,
      env: { ...env, RAW: "QUJD", KEY_PASSWORD: password },
    },
  );
  expect(existsSync(marker)).toBe(false);
  expect(readFileSync(envFile, "utf8")).toContain(
    `TAURI_SIGNING_PRIVATE_KEY_PASSWORD=${password}\n`,
  );
});

it("does not log a private key prefix when its format is invalid", () => {
  const { directory, env } = fixture();
  const privateKey = "SYNTHETIC_SECRET_INVALID!";
  const result = spawnSync(
    "bash",
    ["-c", runBlock(action, "Prepare Tauri signing key", "    ")],
    {
      cwd: directory,
      env: { ...env, RAW: privateKey, KEY_PASSWORD: "" },
      encoding: "utf8",
    },
  );
  expect(result.status).toBe(1);
  expect(`${result.stdout}${result.stderr}`).not.toContain(
    privateKey.slice(0, 10),
  );
});

it("uses the signing action for Linux and Windows without Apple credentials", () => {
  expect(workflow).toContain(
    "uses: ./.github/actions/prepare-tauri-signing-key",
  );
  expect(workflow).toContain(
    "private-key: ${{ secrets.TAURI_SIGNING_PRIVATE_KEY }}",
  );
  expect(workflow).toContain(
    "password: ${{ secrets.TAURI_SIGNING_PRIVATE_KEY_PASSWORD }}",
  );
  expect(workflow).toContain("- os: windows-");
  expect(workflow).toContain("- os: ubuntu-");
  expect(workflow).not.toMatch(
    /os: macos-|APPLE_CERTIFICATE|KEYCHAIN_PASSWORD/,
  );
});
