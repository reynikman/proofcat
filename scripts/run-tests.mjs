#!/usr/bin/env node
import { readdirSync } from "node:fs";
import { spawnSync } from "node:child_process";
import { join } from "node:path";

const testsDir = "tests";
let entries;
try {
  entries = readdirSync(testsDir)
    .filter((name) => name.endsWith(".test.mjs"))
    .sort()
    .map((name) => join(testsDir, name));
} catch (error) {
  console.error(`Failed to read ${testsDir}/: ${error.message}`);
  process.exit(1);
}

if (entries.length === 0) {
  console.error(`No *.test.mjs files found in ${testsDir}/`);
  process.exit(1);
}

const result = spawnSync(process.execPath, ["--test", ...entries], {
  stdio: "inherit",
});

if (result.error) {
  console.error(result.error.message);
  process.exit(1);
}
process.exit(result.status ?? 1);
