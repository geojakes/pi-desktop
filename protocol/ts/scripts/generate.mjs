// Generates src/generated.ts from the protocol's JSON Schema.
// With --check, fails if the committed file is out of date.
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { compile } from "json-schema-to-typescript";

const here = path.dirname(fileURLToPath(import.meta.url));
const schemaPath = path.resolve(here, "../../schema/session-protocol.schema.json");
const outPath = path.resolve(here, "../src/generated.ts");
const schema = JSON.parse(fs.readFileSync(schemaPath, "utf8"));

const banner = "/* Generated from protocol/schema/session-protocol.schema.json by scripts/generate.mjs. Do not edit. */";
const code = await compile(schema, "PiSessionProtocol", {
  bannerComment: banner,
  additionalProperties: false,
  unreachableDefinitions: true,
  style: { singleQuote: false, printWidth: 120 },
});

if (process.argv.includes("--check")) {
  const current = fs.existsSync(outPath) ? fs.readFileSync(outPath, "utf8") : "";
  if (current !== code) {
    console.error("src/generated.ts is out of date. Run `npm run generate` in protocol/ts.");
    process.exit(1);
  }
  console.log("src/generated.ts is up to date.");
} else {
  fs.writeFileSync(outPath, code);
  console.log(`wrote ${path.relative(process.cwd(), outPath)}`);
}
