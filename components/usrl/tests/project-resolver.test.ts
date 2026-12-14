import test from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

import { resolveProject } from "../src/project-resolver.js";

test("resolves across imported files", () => {
  const dir = mkdtempSync(join(tmpdir(), "usrl-project-"));
  const lib = join(dir, "lib.usrl");
  const main = join(dir, "main.usrl");

  writeFileSync(
    lib,
    `
      namespace Lib {
        struct AgentSpec { string AgentId; }
      }
    `,
    "utf8",
  );

  writeFileSync(
    main,
    `
      import "./lib.usrl";
      contract C {
        section S {
          fact A = new AgentSpec { AgentId = "x" };
        }
      }
    `,
    "utf8",
  );

  const result = resolveProject(main);
  assert.equal(result.loader_issues.length, 0);
  assert.equal(result.module_count, 2);
  assert.ok(result.resolution.references.some((r) => r.kind === "constructor" && r.text === "AgentSpec"));
});

test("resolves structured selective import specs", () => {
  const dir = mkdtempSync(join(tmpdir(), "usrl-project-"));
  const lib = join(dir, "lib.usrl");
  const main = join(dir, "main.usrl");

  writeFileSync(
    lib,
    `
      struct AgentSpec { string AgentId; }
    `,
    "utf8",
  );

  writeFileSync(
    main,
    `
      import { AgentSpec } from "./lib.usrl";
      contract C { section S { fact A = new AgentSpec { AgentId = "x" }; } }
    `,
    "utf8",
  );

  const result = resolveProject(main);
  assert.equal(result.loader_issues.length, 0);
  assert.equal(result.modules[0].program.declarations[0].importSpec?.sourcePath, "./lib.usrl");
  assert.deepEqual(result.modules[0].program.declarations[0].importSpec?.names, ["AgentSpec"]);
  assert.ok(result.resolution.references.some((r) => r.kind === "constructor" && r.text === "AgentSpec"));
});

test("reports missing import files", () => {
  const dir = mkdtempSync(join(tmpdir(), "usrl-project-"));
  const main = join(dir, "main.usrl");

  writeFileSync(
    main,
    `
      import "./missing.usrl";
      contract C { section S { fact A = 1; } }
    `,
    "utf8",
  );

  const result = resolveProject(main);
  assert.ok(result.loader_issues.length > 0);
  assert.equal(result.loader_issues[0].code, "IMPORT_NOT_FOUND");
  assert.ok(result.loader_issues[0].message.includes("Import file not found"));
});

test("resolves cyclic and shared imports once in declaration order", (t) => {
  const dir = mkdtempSync(join(tmpdir(), "usrl-imports-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const files = ["root", "a", "common", "b"].map(name => join(dir, name + ".usrl"));
  writeFileSync(files[0], 'import "./a"; import "./b";');
  writeFileSync(files[1], 'import "./common";');
  writeFileSync(files[2], 'import "./root";');
  writeFileSync(files[3], 'import "./common";');
  const result = resolveProject(files[0]);
  assert.deepEqual(result.modules.map(module => module.filePath), files);
  assert.deepEqual(result.loader_issues, []);
});
