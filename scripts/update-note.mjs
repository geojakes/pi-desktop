// Makes the signed note about a release, and the key for it. It needs only
// Node, because it runs beside the private key: see release.yml.
//
// node scripts/update-note.mjs key
//   makes a key pair. The private key is for the release workflow alone, the
//   public one goes into the app.
// node scripts/update-note.mjs sign VERSION MINIMUM_SYSTEM ARCH ARCHIVE URL < NOTES > update.json
//   signs with the private key in UPDATE_PRIVATE_KEY, and makes sure that it
//   belongs to the public key in UPDATE_PUBLIC_KEY.
//
// crates/update/src/feed.rs reads the note.
import { createHash, createPrivateKey, createPublicKey, generateKeyPairSync, sign } from "node:crypto";
import { readFileSync } from "node:fs";

/** The 32 bytes of an Ed25519 public key, as the app has them. */
const bytes = (key) => Buffer.from(key.export({ format: "jwk" }).x, "base64url").toString("base64");

function stop(why) {
  console.error(`update-note: ${why}`);
  process.exit(1);
}

const [what, ...args] = process.argv.slice(2);
if (what === "key" && args.length === 0) {
  const { privateKey, publicKey } = generateKeyPairSync("ed25519");
  console.log(`private (secret UPDATE_PRIVATE_KEY): ${privateKey.export({ format: "der", type: "pkcs8" }).toString("base64")}`);
  console.log(`public (variable UPDATE_PUBLIC_KEY): ${bytes(publicKey)}`);
} else if (what === "sign" && args.length === 5) {
  const [version, minimumSystem, arch, archive, url] = args;
  let key;
  try {
    const secret = Buffer.from(process.env.UPDATE_PRIVATE_KEY ?? "", "base64");
    key = createPrivateKey({ key: secret, format: "der", type: "pkcs8" });
  } catch {
    stop("UPDATE_PRIVATE_KEY is not a private key");
  }
  if (key.asymmetricKeyType !== "ed25519") stop("UPDATE_PRIVATE_KEY is not an Ed25519 key");
  if (bytes(createPublicKey(key)) !== process.env.UPDATE_PUBLIC_KEY) stop("the two keys do not belong together");
  const content = readFileSync(archive);
  const about = { url, size: content.length, sha256: createHash("sha256").update(content).digest("hex") };
  const notes = readFileSync(0, "utf8").trim();
  // The signature is over this text as it stands.
  const release = JSON.stringify({ version, notes, minimumSystem, archives: { [arch]: about } });
  console.log(JSON.stringify({ release, signature: sign(null, Buffer.from(release), key).toString("base64") }));
} else {
  stop("usage: update-note.mjs key | sign VERSION MINIMUM_SYSTEM ARCH ARCHIVE URL");
}
