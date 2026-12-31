/**
 * Every downloaded build input is checked before it is used.
 *
 * Pinned here where the publisher offers no checksum (recorded from the download
 * on first use; update a pin together with its version). Otherwise the
 * publisher's own checksum file is used, which catches a damaged or truncated
 * download but not a compromised host.
 */
import { createHash } from "node:crypto";
import { createReadStream, createWriteStream, existsSync, mkdirSync, renameSync, rmSync } from "node:fs";
import path from "node:path";
import { Readable } from "node:stream";
import { pipeline } from "node:stream/promises";

const PINS = {
  "postgresql-17.7-1-windows-x64-binaries.zip":
    "2aacc055d9bac49763ac0164759c13866bc0235123d7ffdbb6a6aaa20dc25d9a",
  "Postgres-2.9.6-17.dmg":
    "b38bb00b8c8702a568270aab85995c550f7f93d1503b818efdc5ff9a519b7168",
  "pgvector-0.8.7.zip":
    "7b3b8188a5cc0aa96db3c8f3fca1e78a8a612c46545065490c76448705c6b29e",
};

/** The CLIP model files, by path under the model folder. */
export const MODEL_PINS = {
  "Xenova/clip-vit-base-patch32/config.json":
    "493ef57ff783e42d1530c91b53469b7fdf8db8a9c1408e86998fcb7899a4f495",
  "Xenova/clip-vit-base-patch32/onnx/text_model_quantized.onnx":
    "73baab855d406190da9faa498cfedf65f15cf309f4cc7385b7b032e6d08e5c3a",
  "Xenova/clip-vit-base-patch32/onnx/vision_model_quantized.onnx":
    "583fd1110a514667812fee7d684952aaf82a99b959760c8d7dca7e0ab9839299",
  "Xenova/clip-vit-base-patch32/preprocessor_config.json":
    "6f638fb9401a6d6296feff533ee7efe657b787c49f954f82f5906b36ef2a1b1f",
  "Xenova/clip-vit-base-patch32/tokenizer.json":
    "f7f3b7af117d467b58374797691a6438d3e6b9e9cef800dfd5dced7f697a90cd",
  "Xenova/clip-vit-base-patch32/tokenizer_config.json":
    "60ba2912bc6344c94bc16bbdec27fa1209409167b6f2fdf3cfe9e65462ea3967",
};

export async function sha256(file) {
  const hash = createHash("sha256");
  for await (const chunk of createReadStream(file)) hash.update(chunk);
  return hash.digest("hex");
}

async function published(url) {
  const zip = url.split("/").pop();
  const node = url.startsWith("https://nodejs.org/dist/");
  const source = node ? url.replace(zip, "SHASUMS256.txt") : `${url}.sha256`;
  const response = await fetch(source);
  if (!response.ok) throw new Error(`no checksum for ${zip}: add it to scripts/verify-download.mjs`);
  const lines = (await response.text()).trim().split("\n");
  const line = node ? lines.find((entry) => entry.trim().endsWith(zip)) : lines[0];
  return line?.trim().split(/\s+/)[0].toLowerCase();
}

/** Throws, and deletes the file, if it is not what it should be. */
export async function verifyDownload(url, file) {
  const want = PINS[path.basename(file)] ?? (await published(url));
  const got = await sha256(file);
  if (got !== want) {
    rmSync(file, { force: true });
    throw new Error(`checksum mismatch for ${path.basename(file)}\n  expected ${want}\n  got      ${got}`);
  }
}

/**
 * Fetch the shipped CLIP model into `dir` and check every file. Plain downloads:
 * loading the model to fetch it failed on the Windows build machine.
 */
export async function fetchModels(dir) {
  for (const [file, want] of Object.entries(MODEL_PINS)) {
    const target = path.join(dir, file);
    if (existsSync(target) && (await sha256(target)) === want) continue;
    const [owner, model, ...rest] = file.split("/");
    const url = `https://huggingface.co/${owner}/${model}/resolve/main/${rest.join("/")}`;
    const partial = `${target}.part`;
    mkdirSync(path.dirname(target), { recursive: true });
    for (let attempt = 1; ; attempt++) {
      try {
        const response = await fetch(url);
        if (!response.ok) throw new Error(`download failed (${response.status}) for ${url}`);
        await pipeline(Readable.fromWeb(response.body), createWriteStream(partial));
        if ((await sha256(partial)) !== want) throw new Error(`checksum mismatch for ${file}`);
        break;
      } catch (error) {
        rmSync(partial, { force: true });
        if (attempt === 4) throw error;
        await new Promise((resolve) => setTimeout(resolve, 2000 * attempt));
      }
    }
    renameSync(partial, target);
  }
}
