import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";

const source = await readFile(new URL("../src/main.js", import.meta.url), "utf8");

function functionBody(name) {
  const start = source.indexOf(`async function ${name}(`);
  assert.notEqual(start, -1, `${name} must exist`);
  const end = source.indexOf("\nasync function ", start + 1);
  assert.notEqual(end, -1, `${name} must be followed by another function`);
  return source.slice(start, end);
}

test("contacts are captured before Start without requiring blur", () => {
  assert.match(source, /byId\("off-contacts"\)\.oninput\s*=/);
  assert.doesNotMatch(source, /byId\("off-contacts"\)\.onchange\s*=/);
  assert.match(functionBody("startOffload"), /reportContacts:\s*off\.contacts/);
});

test("resume is offered only for unfinished history jobs", () => {
  assert.doesNotMatch(source, /id="off-resume-job"/);
  assert.match(source, /verdict \? "" : `<button class="off-hist-resume/);
});

test("starting or resuming clears evidence from a previous job", () => {
  for (const body of [
    functionBody("resumeOffloadJob"),
    functionBody("startOffload"),
  ]) {
    assert.match(body, /off\.verifyReport = null/);
    assert.match(body, /off\.verifyError = ""/);
    assert.match(body, /off\.supportPath = ""/);
  }
});

test("support bundles are available from unfinished history rows", () => {
  assert.match(source, /class="off-hist-support/);
  assert.match(source, /saveSupportBundle\(button\.dataset\.job, button\)/);
  const body = functionBody("saveSupportBundle");
  assert.match(body, /if \(off\.historyOpen\) off\.historyError = ""/);
  assert.match(body, /else off\.error = ""/);
});

test("progress and localized contacts have accessible semantics", () => {
  assert.equal((source.match(/role="progressbar"/g) || []).length, 2);
  for (const attribute of ["aria-valuemin", "aria-valuemax", "aria-valuenow", "aria-live"]) {
    assert.match(source, new RegExp(attribute));
  }
  assert.match(source, /<label class="off-notes-field"><span>\$\{t\("offContacts"\)\}<\/span>/);
  assert.equal((source.match(/offContactsPlaceholder:/g) || []).length, 4);
});

test("every contact sheet string exists in all four locales", () => {
  // `t()` falls back to English silently, so a key added to one locale looks
  // finished and ships half-translated. Counting is the only guard there is.
  const keys = source.match(/\boffSheet[A-Za-z]*(?=:)/g) || [];
  assert.notEqual(keys.length, 0, "the contact sheet must have localized strings");
  for (const key of new Set(keys)) {
    assert.equal(
      (source.match(new RegExp(`\\b${key}:`, "g")) || []).length,
      4,
      `${key} must be present in all four locales`,
    );
  }
});

test("a contact sheet is built for a folder and never blocks on a job", () => {
  // The command takes a path: a finished job may have ejected its destination,
  // a failed job has no evidence at all, and the moment a card most needs
  // looking at is before it is formatted.
  assert.match(source, /invoke\("offload_contact_sheet", \{ path: root \}\)/);
  // The page stays a file. Frames must not cross IPC into a view that
  // re-renders the whole screen on every click.
  assert.doesNotMatch(source, /imageDataUri|data:image\/jpeg/);
});

test("computeSafeToFormatUiState withholds SAFE_TO_FORMAT on warnings, failed reverify, or history view", () => {
  const fnStart = source.indexOf("function computeSafeToFormatUiState(");
  assert.notEqual(fnStart, -1, "computeSafeToFormatUiState must exist");
  const fnEnd = source.indexOf("\nfunction verdictHeroHtml(", fnStart);
  assert.notEqual(fnEnd, -1);
  const fnCode = source.slice(fnStart, fnEnd);
  const compute = new Function(`${fnCode}; return computeSafeToFormatUiState;`)();

  const cleanSafe = { verdict: "SAFE_TO_FORMAT", safeToFormat: true, warnings: [] };
  assert.equal(compute(cleanSafe, {}).isSafe, true);
  assert.equal(
    compute({ ...cleanSafe, warnings: ["Auto-eject unsupported"] }, {}).isSafe,
    false,
  );
  assert.equal(
    compute(cleanSafe, { verifyError: "Volume identity mismatch" }).isSafe,
    false,
  );
  assert.equal(
    compute(cleanSafe, { verifyReport: { summary: { success: false } } }).isSafe,
    false,
  );
  assert.equal(
    compute(cleanSafe, { fromHistory: true }).isSafe,
    false,
  );
  assert.equal(
    compute({ verdict: "SAFE_TO_FORMAT", safeToFormat: false, warnings: [] }, {}).isSafe,
    false,
  );
});

test("offload event listeners filter stale jobIds", () => {
  assert.match(source, /listen\("offload-progress",[\s\S]{0,160}e\.payload\.jobId !== off\.jobId/);
  assert.match(source, /listen\("offload-complete",[\s\S]{0,160}e\.payload\.jobId !== off\.jobId/);
  assert.match(source, /listen\("offload-error",[\s\S]{0,160}e\.payload\.jobId !== off\.jobId/);
});
