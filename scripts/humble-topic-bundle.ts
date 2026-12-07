import { createHash } from "node:crypto";
import { createReadStream } from "node:fs";
import { mkdir, readFile, realpath, stat, writeFile } from "node:fs/promises";
import path from "node:path";
import type { IrPackage } from "./rosidl-dts.ts";

// Match the M0-04 canonical JSON format, sorted keys/entries and LF source
// normalization. This is a versioned deployment generator, not native RIHS.
const FORMAT = "rclweb-schema-bundle-v1";
const REVISION = "rcl-web-humble-topics-v1";
const RECEIPT = "rclweb-humble-native-topic-v1";
const MAX_BYTES = 1_048_576;
const MAX_SOURCES = 64;
const MAX_EDGES = 256;
const PKG = /^[a-z][a-z0-9_]*$/;
const MSG = /^[A-Z][A-Za-z0-9]*$/;
const compare = (a: string, b: string) => a < b ? -1 : a > b ? 1 : 0;

function normalizedSource(source: string): string {
  return source.replace(/\r\n?/g, "\n").split("\n")
    .map((line) => line.replace(/[\t ]+$/g, "")).join("\n").replace(/\n*$/, "\n");
}

type NativeBundle = {
  name: string;
  text: string;
  sha256: string;
  typeName: string;
};

type HumbleBundles = {
  bundles: NativeBundle[];
  libraries: Record<string, string>;
};

async function installedPackage(dir: string, pkg: string) {
  const absolute = path.resolve(dir);
  if (!PKG.test(pkg) || path.basename(absolute) !== pkg || path.basename(path.dirname(absolute)) !== "share") {
    throw new Error("expected an installed ROS package at <prefix>/share/<package>");
  }
  const prefix = await realpath(path.resolve(absolute, "../.."));
  const share = path.join(prefix, "share", pkg);
  if (await realpath(absolute) !== share) {
    throw new Error("the installed package must reside inside its prefix");
  }
  const resource = path.join(prefix, "share", "ament_index", "resource_index", "rosidl_interfaces", pkg);
  const registered = new Set((await readFile(resource, "utf8")).split(/\r?\n/));
  return { prefix, share, registered };
}

export async function humbleBundles(dir: string, pkg: IrPackage, provision: boolean): Promise<HumbleBundles> {
  const { prefix, share, registered } = await installedPackage(dir, pkg.name);
  if (!pkg.messages.length || pkg.messages.length > 256) {
    throw new Error("checked Humble supports 1..256 installed custom topics");
  }

  const definitions = new Map(pkg.messages.map((message) => [message.typeName, message]));
  for (const message of pkg.messages) {
    if (!MSG.test(message.nsKey) || message.typeName !== `${pkg.name}/msg/${message.nsKey}`) {
      throw new Error(`invalid installed topic type ${message.typeName}`);
    }
    for (const ext of ["msg", "idl"]) {
      const relative = `msg/${message.nsKey}.${ext}`;
      const expected = path.join(share, relative);
      if (!registered.has(relative) || await realpath(expected) !== expected || !(await stat(expected)).isFile()) {
        throw new Error(`missing or external installed rosidl artifact ${relative}`);
      }
    }
    // Metadata for Jazzy must go through the authoritative RIHS path.
    try {
      await stat(path.join(share, "msg", `${message.nsKey}.json`));
      throw new Error("the installation contains Jazzy RIHS metadata; use --checked-jazzy");
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== "ENOENT") throw error;
    }
  }

  const bundles = pkg.messages.map(({ typeName }) => {
    const visiting = new Set<string>();
    const visited = new Set<string>();
    const edges = new Map<string, { from: string; to: string }>();
    function collect(name: string): void {
      if (visiting.has(name) || visiting.size >= 32) throw new Error(`cyclic or too-deep Humble topic dependency ${name}`);
      if (visited.has(name)) return;
      const def = definitions.get(name);
      if (!def || def.installedSource === undefined) {
        throw new Error(`Humble checked topic dependency must be in the same installed package: ${name}`);
      }
      visiting.add(name);
      visited.add(name);
      for (const field of def.layout) {
        if (field.kind !== "named") continue;
        edges.set(`${name}\0${field.typeName}`, { from: name, to: field.typeName });
        if (edges.size > MAX_EDGES) throw new Error(`too many dependencies for checked topic ${typeName}`);
        collect(field.typeName);
      }
      visiting.delete(name);
      if (visited.size > MAX_SOURCES) throw new Error(`too many sources for checked topic ${typeName}`);
    }
    collect(typeName);
    const sources = [...visited].sort(compare).map((name) => ({
      content: normalizedSource(definitions.get(name)!.installedSource!),
      encoding: "ROS2_INTERFACE_TEXT",
      type_name: name,
    }));
    // These object keys are in the same ASCII order as stableJsonCompact.
    const text = JSON.stringify({
      dependency_graph: [...edges].sort(([a], [b]) => compare(a, b)).map(([, edge]) => edge),
      format: FORMAT,
      generator_revision: REVISION,
      root_type_name: typeName,
      sources,
    }) + "\n";
    if (Buffer.byteLength(text) > MAX_BYTES) throw new Error(`bundle exceeds byte ceiling for ${typeName}`);
    return { name: typeName.replaceAll("/", "."), typeName, text, sha256: createHash("sha256").update(text).digest("hex") };
  });

  const libraries: Record<string, string> = {};
  for (const suffix of ["rosidl_generator_c", "rosidl_typesupport_c", "rosidl_typesupport_fastrtps_c"]) {
    const lib = `lib${pkg.name}__${suffix}.so`;
    const file = path.join(prefix, "lib", lib);
    const resolved = await realpath(file);
    if (!resolved.startsWith(path.join(prefix, "lib") + path.sep) || !(await stat(resolved)).isFile()) {
      throw new Error(`missing or external installed native artifact ${lib}`);
    }
    if (provision) {
      const hash = createHash("sha256");
      for await (const chunk of createReadStream(resolved)) hash.update(chunk);
      libraries[lib] = hash.digest("hex");
    }
  }

  return { bundles, libraries };
}

export async function writeHumbleBundles(out: string, { bundles, libraries }: HumbleBundles): Promise<void> {
  await mkdir(out, { recursive: true });
  for (const bundle of bundles) {
    // Don't rewrite an existing trusted deployment in place. Operators
    // provision from a fresh install and activate a fresh bundle directory.
    await writeFile(path.join(out, `${bundle.name}.bundle.json`), bundle.text, { flag: "wx" });
    await writeFile(path.join(out, `${bundle.name}.native.json`), JSON.stringify({
      format: RECEIPT,
      bundle_sha256: bundle.sha256,
      libraries,
    }) + "\n", { flag: "wx" });
  }
}
