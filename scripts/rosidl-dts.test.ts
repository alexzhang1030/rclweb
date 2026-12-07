import { describe, expect, test } from "bun:test";
import { mkdtemp, readFile, writeFile, mkdir, rm } from "node:fs/promises";
import { createHash } from "node:crypto";
import { stableJsonCompact } from "./cdr-corpus.ts";
import { tmpdir } from "node:os";
import path from "node:path";
import { expectedTopicBundleSha, expectedTopicRihs, registerGeneratedInterfaces } from "../typescript/src/generated-codecs.ts";
import {
  PROJECT_PACKAGE_RELS,
  USER_HELP,
  buildFromDirs,
  buildIr,
  buildProject,
  constantValueExpr,
  defaultExprFor,
  isDirectoryOut,
  parseCli,
  parseInterfaceSection,
  parseTypeExpr,
  resolveNamedType,
  runCli,
  runUserCli,
  tsTypeFor,
} from "./rosidl-dts.ts";

const ROOT = path.resolve(import.meta.dir, "..");

describe("rosidl-dts parser", () => {
  test("parses primitives, bounds, arrays, and named types", () => {
    expect(parseTypeExpr("bool")).toEqual({
      ok: true,
      type: { base: { kind: "primitive", name: "bool" }, array: { kind: "none" } },
    });
    expect(parseTypeExpr("int32[3]").ok && parseTypeExpr("int32[3]")).toMatchObject({
      ok: true,
      type: { array: { kind: "fixed", size: 3 } },
    });
    expect(parseTypeExpr("float64[<=4]").ok && parseTypeExpr("float64[<=4]")).toMatchObject({
      ok: true,
      type: { array: { kind: "bounded", size: 4 } },
    });
    expect(parseTypeExpr("uint8[]").ok && parseTypeExpr("uint8[]")).toMatchObject({
      ok: true,
      type: { array: { kind: "unbounded" } },
    });
    expect(parseTypeExpr("string<=16")).toEqual({
      ok: true,
      type: { base: { kind: "string", wide: false, bound: 16 }, array: { kind: "none" } },
    });
    expect(parseTypeExpr("builtin_interfaces/Time")).toEqual({
      ok: true,
      type: { base: { kind: "named", raw: "builtin_interfaces/Time" }, array: { kind: "none" } },
    });
    expect(parseTypeExpr("sequence<int32>").ok).toBe(false);
    expect(parseTypeExpr("").ok).toBe(false);
  });

  test("parses fields, constants, and comments", () => {
    const parsed = parseInterfaceSection(`
# comment
uint8 INT8 = 1
string name
uint32 offset 0
PointField[] fields
`);
    expect(parsed.ok).toBe(true);
    if (!parsed.ok) return;
    expect(parsed.parsed.constants).toEqual([
      {
        name: "INT8",
        type: { base: { kind: "primitive", name: "uint8" }, array: { kind: "none" } },
        value: "1",
      },
    ]);
    expect(parsed.parsed.fields.map((f) => f.name)).toEqual(["name", "offset", "fields"]);
    expect(parsed.parsed.fields[1]?.defaultText).toBe("0");
    const bounds = parseInterfaceSection(
      "float64[<=4] bounded_f64\nstring<=16 bounded_string\nwstring<=16 bounded_wstring\n",
    );
    expect(bounds.ok && bounds.parsed.fields.map((f) => f.name)).toEqual([
      "bounded_f64",
      "bounded_string",
      "bounded_wstring",
    ]);
  });

  test("rejects malformed field lines", () => {
    expect(parseInterfaceSection("int32").ok).toBe(false);
    expect(parseInterfaceSection("# only comments").ok).toBe(true);
    expect(parseInterfaceSection("").ok).toBe(true);
    expect(parseInterfaceSection("int32 9bad = 1").ok).toBe(false);
  });
});

describe("rosidl-dts type mapping", () => {
  const id = (name: string) => name.split("/").pop()!;

  test("maps ROS IDL types to rcl-web TypeScript", () => {
    const boolT = parseTypeExpr("bool");
    const i64 = parseTypeExpr("int64");
    const bytes = parseTypeExpr("uint8[]");
    const fixed = parseTypeExpr("int32[3]");
    const seq = parseTypeExpr("float64[<=4]");
    const named = parseTypeExpr("pkg/msg/Foo");
    expect(boolT.ok && tsTypeFor(boolT.type, id)).toBe("boolean");
    expect(i64.ok && tsTypeFor(i64.type, id)).toBe("bigint");
    expect(bytes.ok && tsTypeFor(bytes.type, id)).toBe("Uint8Array");
    expect(fixed.ok && tsTypeFor(fixed.type, id)).toBe("[number, number, number]");
    expect(seq.ok && tsTypeFor(seq.type, id)).toBe("number[]");
    expect(named.ok && tsTypeFor(named.type, id)).toBe("Foo");
    expect(bytes.ok && defaultExprFor(bytes.type, id)).toBe("new Uint8Array()");
    expect(fixed.ok && defaultExprFor(fixed.type, id)).toBe("[0, 0, 0]");
    expect(constantValueExpr("1", i64.ok ? i64.type : bytes.type)).toBe("1n");
  });

  test("resolves short, pkg/Name, and fully qualified names", () => {
    const catalog = new Map([
      [
        "sensor_msgs/msg/PointField",
        { typeName: "sensor_msgs/msg/PointField", shortName: "PointField", packageName: "sensor_msgs" },
      ],
      [
        "std_msgs/msg/Header",
        { typeName: "std_msgs/msg/Header", shortName: "Header", packageName: "std_msgs" },
      ],
    ]);
    expect(resolveNamedType("PointField", "sensor_msgs", catalog)).toEqual({
      ok: true,
      typeName: "sensor_msgs/msg/PointField",
    });
    expect(resolveNamedType("std_msgs/Header", "sensor_msgs", catalog)).toEqual({
      ok: true,
      typeName: "std_msgs/msg/Header",
    });
    expect(resolveNamedType("std_msgs/msg/Header", "sensor_msgs", catalog)).toEqual({
      ok: true,
      typeName: "std_msgs/msg/Header",
    });
    expect(resolveNamedType("Missing", "sensor_msgs", catalog).ok).toBe(false);
  });
});

describe("rosidl-dts emit", () => {
  test("CLI parsing", () => {
    expect(parseCli(["--write"])).toEqual({ ok: true, cli: { mode: "write" } });
    expect(parseCli(["--check"])).toEqual({ ok: true, cli: { mode: "check" } });
    expect(parseCli(["--write", "--check"]).ok).toBe(false);
    expect(parseCli(["gen", "--package", "p", "--out", "p.d.ts"])).toMatchObject({
      ok: true,
      cli: { mode: "emit", dirs: ["p"], out: "p.d.ts", runtime: false },
    });
    expect(parseCli(["--package", "p", "--out", "p.d.ts"])).toMatchObject({
      ok: true,
      cli: { mode: "emit", dirs: ["p"], out: "p.d.ts", runtime: false },
    });
    expect(parseCli(["--package", "p", "--out", "p.ts"])).toMatchObject({
      ok: true,
      cli: { runtime: true },
    });
    expect(isDirectoryOut("out")).toBe(true);
    expect(isDirectoryOut("out/pkg.d.ts")).toBe(false);
  });

  test("loads installed Jazzy RIHS, detects same-width drift, and never emits a fallback", async () => {
    const root = await mkdtemp(path.join(tmpdir(), "checked-jazzy-"));
    try {
      const dir = path.join(root, "share", "rclweb_external_fixture");
      const msg = path.join(dir, "msg");
      const legacyOut = path.join(root, "legacy.ts");
      const out = path.join(root, "checked.ts");
      await mkdir(msg, { recursive: true });
      await writeFile(path.join(dir, "package.xml"), "<package><name>rclweb_external_fixture</name></package>");
      const nativeSource = "string label\nint32 count\nuint8[<=8] flags\n";
      const readingSrc = path.join(msg, "Reading.msg");
      const readingJson = path.join(msg, "Reading.json");
      const envelope = "rclweb_external_fixture/msg/Envelope";
      const reading = "rclweb_external_fixture/msg/Reading";
      const ri = "RIHS01_82fe147d63ac5c82877312482b9609b35df742f94d4ff7e7456728a034104c07";
      const ei = "RIHS01_cbb0ea85e363dacb9c3a42b5d4e51714d1421e94d937ae9f4986197c9cbeb96e";
      const field = (name: string, type_id: number, capacity = 0, nested_type_name = "") => ({
        name, type: { type_id, capacity, string_capacity: 0, nested_type_name }, default_value: "",
      });
      const readingRow = {
        type_name: reading, fields: [field("label", 17), field("count", 6), field("flags", 99, 8)],
      };
      const metadata = (description: object, referenced_type_descriptions: object[], hashes: Record<string, string>) =>
        JSON.stringify({
          type_description_msg: { type_description: description, referenced_type_descriptions },
          type_hashes: Object.entries(hashes).map(([type_name, hash_string]) => ({ type_name, hash_string })),
        });
      await writeFile(readingSrc, nativeSource);
      await writeFile(path.join(msg, "Envelope.msg"), "Reading reading\nfloat64[2] vector\n");
      await writeFile(path.join(msg, "Envelope.json"), metadata({
        type_name: envelope, fields: [field("reading", 1, 0, reading), field("vector", 59, 2)],
      }, [readingRow], { [envelope]: ei, [reading]: ri }));
      const args = ["gen", "--checked-jazzy", "--package", dir, "--out", out];
      expect(await runUserCli(args, root)).toBe(1);
      expect(await Bun.file(out).exists()).toBe(false);

      await writeFile(readingJson, metadata(readingRow, [], { [reading]: ri }));
      await writeFile(path.join(msg, "Reading.idl"), "// rosidl-generated peer of Reading.msg");
      expect(await runUserCli(args, root)).toBe(0);
      const checked = await readFile(out, "utf8");
      expect(checked).toContain(`topicRihs: {${JSON.stringify(envelope)}:${JSON.stringify(ei)},${JSON.stringify(reading)}:${JSON.stringify(ri)}}`);

      await writeFile(readingSrc, nativeSource.replace("int32 count", "float32 count"));
      expect(await runUserCli(args, root)).toBe(1);
      expect(await readFile(out, "utf8")).toBe(checked);

      await writeFile(readingSrc, nativeSource);
      await writeFile(readingJson, metadata(readingRow, [], { [reading]: `RIHS01_${"b".repeat(64)}` }));
      expect(await runUserCli(args, root)).toBe(1);

      await writeFile(path.join(msg, "Other.idl"), "// standalone OMG IDL is not supported");
      expect(await runUserCli(args, root)).toBe(1);
      expect(await runUserCli(["gen", "--package", dir, "--out", legacyOut], root)).toBe(1);
      expect(parseCli(["gen", "--checked-jazzy", "--package", dir, "--out", "checked.d.ts"]).ok).toBe(false);
      expect(parseCli(["gen", "--checked-jazzy", "--root", dir, "--out", out]).ok).toBe(false);
    } finally {
      await rm(root, { recursive: true, force: true });
    }
  });

  test("registers complete checked catalogs without a mutable fallback", () => {
    const a = "checked_catalog_fixture/msg/A";
    const b = "checked_catalog_fixture/msg/B";
    const hash = `RIHS01_${"2".repeat(64)}`;
    const topics = new Set([a, b]);
    const layouts = { [a]: [], [b]: [] };
    const common = { topics, layouts, operations: {}, create: () => undefined };
    expect(() => registerGeneratedInterfaces({ ...common, topicRihs: { [a]: hash } }))
      .toThrow("requires an installed RIHS for every topic");
    expect(expectedTopicRihs(a)).toBeUndefined();
    expect(() => registerGeneratedInterfaces({
      ...common, topicRihs: { [a]: hash, [b]: `RIHS01_${"a".repeat(64)}` },
    })).toThrow("invalid or conflicting installed Jazzy topic identity");
    expect(expectedTopicRihs(a)).toBeUndefined();
    const topicRihs = { [a]: hash, [b]: hash };
    const catalog = { ...common, topicRihs };
    registerGeneratedInterfaces(catalog);
    expect(expectedTopicRihs(a)).toBe(hash);
    topicRihs[a] = `RIHS01_${"3".repeat(64)}`;
    expect(expectedTopicRihs(a)).toBe(hash);
    expect(() => registerGeneratedInterfaces(catalog)).toThrow("conflicting installed Jazzy topic identity");
    expect(expectedTopicRihs("std_msgs/msg/String")).toBeUndefined();
  });

  test("emits srv and action section classes", () => {
    const built = buildIr([
      {
        name: "demo_pkg",
        dir: "/tmp/demo_pkg",
        messages: [
          {
            typeName: "demo_pkg/msg/Ping",
            packageName: "demo_pkg",
            shortName: "Ping",
            fields: [
              {
                name: "n",
                type: { base: { kind: "primitive", name: "int32" }, array: { kind: "none" } },
              },
            ],
            constants: [],
          },
        ],
        services: [
          {
            typeName: "demo_pkg/srv/Echo",
            packageName: "demo_pkg",
            shortName: "Echo",
            request: {
              fields: [
                {
                  name: "input",
                  type: { base: { kind: "named", raw: "Ping" }, array: { kind: "none" } },
                },
              ],
              constants: [],
            },
            response: {
              fields: [
                {
                  name: "ok",
                  type: { base: { kind: "primitive", name: "bool" }, array: { kind: "none" } },
                },
              ],
              constants: [],
            },
          },
        ],
        actions: [
          {
            typeName: "demo_pkg/action/Go",
            packageName: "demo_pkg",
            shortName: "Go",
            goal: {
              fields: [
                {
                  name: "target",
                  type: { base: { kind: "primitive", name: "int32" }, array: { kind: "none" } },
                },
              ],
              constants: [],
            },
            result: {
              fields: [
                {
                  name: "done",
                  type: { base: { kind: "primitive", name: "bool" }, array: { kind: "none" } },
                },
              ],
              constants: [],
            },
            feedback: {
              fields: [
                {
                  name: "progress",
                  type: { base: { kind: "primitive", name: "float32" }, array: { kind: "none" } },
                },
              ],
              constants: [],
            },
          },
        ],
      },
    ]);
    expect(built.ok).toBe(true);
    if (!built.ok) return;
    expect(built.dts).toContain('static readonly typeName: "demo_pkg/srv/Echo_Request"');
    expect(built.dts).toContain("export declare const Echo:");
    expect(built.dts).toContain("export declare const Go:");
    expect(built.dts).toContain("readonly Goal: typeof Go_Goal");
    expect(built.ts).toContain("input = new Ping()");
    expect(built.ts).toContain("export const demo_pkg = {");
    expect(built.ts).toContain("srv: { Echo },");
    expect(built.ts).toContain("action: { Go },");
  });

  test("loads the project interface set", async () => {
    const dirs = PROJECT_PACKAGE_RELS.map((rel) => path.join(ROOT, rel));
    const built = await buildFromDirs(dirs);
    expect(built.ok).toBe(true);
    if (!built.ok) return;
    expect(built.packages.map((p) => p.name)).toContain("std_msgs");
    expect(built.packages.map((p) => p.name)).toContain("geometry_msgs");
    expect(built.packages.map((p) => p.name)).toContain("rclweb_cdr_interfaces");
    expect(built.packages.map((p) => p.name)).not.toContain("test_msgs");
    expect(built.dts).toContain('static readonly typeName: "std_msgs/msg/String"');
    expect(built.dts).toContain('static readonly typeName: "sensor_msgs/msg/PointCloud2"');
    expect(built.dts).toContain("static readonly FLOAT32: number");
    expect(built.dts).toContain("fixed_i32: [number, number, number]");
    expect(built.dts).toContain("bytes_value: Uint8Array");
    expect(built.dts).toContain("int64_value: bigint");
    expect(built.dts).toContain("export declare const EchoNested:");
    expect(built.dts).toContain("export declare const MeasureSequence:");
    expect(built.ts).toContain('static readonly typeName = "rclweb_cdr_interfaces/msg/NestedSample" as const');
    expect(built.ts).toContain("scalars = new PrimitiveScalars()");
    expect(built.ts).toContain("static readonly INT8 = 1");
  });

  test("writes a package DTS and rejects OMG-only directories", async () => {
    const dir = await mkdtemp(path.join(tmpdir(), "rosidl-dts-"));
    await mkdir(path.join(dir, "msg"));
    await writeFile(path.join(dir, "msg", "Hi.msg"), "string data\n");
    await writeFile(path.join(dir, "package.xml"), "<package><name>tmp_pkg</name></package>\n");
    const out = path.join(dir, "tmp_pkg.d.ts");
    const code = await runCli(["--package", dir, "--out", out], ROOT);
    expect(code).toBe(0);
    const dts = await readFile(out, "utf8");
    expect(dts).toContain('static readonly typeName: "tmp_pkg/msg/Hi"');
    expect(dts).toContain("export declare const tmp_pkg:");
  });

  test("rejects OMG .idl in a package", async () => {
    const dir = await mkdtemp(path.join(tmpdir(), "rosidl-idl-"));
    await mkdir(path.join(dir, "msg"));
    await writeFile(path.join(dir, "msg", "Hi.idl"), "struct Hi { string data; };\n");
    const out = path.join(dir, "out.d.ts");
    const code = await runCli(["--package", dir, "--out", out], ROOT);
    expect(code).toBe(1);
  });
});

describe("rosidl-dts project artifacts", () => {
  test("--check matches --write output", async () => {
    const built = await buildProject(ROOT);
    expect(built.ok).toBe(true);
    if (!built.ok) return;
    const code = await runCli(["--check"], ROOT);
    // Before the first write this may drift; the generate step in this change
    // commits matching artifacts. A missing file is a hard fail after write.
    expect(code).toBe(0);
  });

  test("npx rcl-web gen prints help and rejects repo --write", async () => {
    const help = await runUserCli([]);
    expect(help).toBe(2);
    const write = await runUserCli(["--write"], ROOT);
    expect(write).toBe(2);
    const dir = await mkdtemp(path.join(tmpdir(), "rcl-web-gen-"));
    await mkdir(path.join(dir, "msg"));
    await writeFile(path.join(dir, "msg", "Status.msg"), "float64 battery\n");
    await writeFile(path.join(dir, "package.xml"), "<package><name>my_interfaces</name></package>\n");
    const out = path.join(dir, "my_interfaces.ts");
    const code = await runUserCli(["gen", "--package", dir, "--out", out], ROOT);
    expect(code).toBe(0);
    const ts = await readFile(out, "utf8");
    expect(ts).toContain("npx rcl-web gen");
    expect(ts).toContain('static readonly typeName = "my_interfaces/msg/Status" as const');
    expect(ts).toContain("export const my_interfaces = {");
    expect(USER_HELP).toContain("npx rcl-web gen --package");
  });
});


describe("Humble checked topic deployments", () => {
  test("derives recursive canonical bundles and binds native receipts to installed files", async () => {
    const work = await mkdtemp(path.join(tmpdir(), "checked-humble-"));
    const pkg = "humble_fixture";
    const rootType = `${pkg}/msg/Outer`;
    const childType = `${pkg}/msg/Reading`;
    const libraries = ["rosidl_generator_c", "rosidl_typesupport_c", "rosidl_typesupport_fastrtps_c"]
      .map((suffix) => `lib${pkg}__${suffix}.so`);
    const sha = (value: string) => createHash("sha256").update(value).digest("hex");
    const install = async (dir: string, primitive = "int32") => {
      const prefix = path.join(work, dir);
      const pkgDir = path.join(prefix, "share", pkg);
      const index = path.join(prefix, "share", "ament_index", "resource_index", "rosidl_interfaces");
      const libDir = path.join(prefix, "lib");
      await Promise.all([mkdir(index, { recursive: true }), mkdir(path.join(pkgDir, "msg"), { recursive: true }), mkdir(libDir, { recursive: true })]);
      await writeFile(path.join(index, pkg), "msg/Outer.msg\nmsg/Outer.idl\nmsg/Reading.msg\nmsg/Reading.idl");
      await writeFile(path.join(pkgDir, "package.xml"), `<package><name>${pkg}</name></package>`);
      await writeFile(path.join(pkgDir, "msg", "Outer.msg"), "Reading nested  \r\n\r\n");
      await writeFile(path.join(pkgDir, "msg", "Reading.msg"), `${primitive} count\n`);
      for (const name of ["Outer", "Reading"]) await writeFile(path.join(pkgDir, "msg", `${name}.idl`), "generated");
      for (const lib of libraries) await writeFile(path.join(libDir, lib), `fixture:${primitive}:${lib}`);
      return { pkgDir, libDir };
    };
    try {
      const good = await install("good");
      const stale = await install("stale", "float32");
      const args = (flag: string, dir: string, out: string) => ["gen", flag, "--package", dir, "--out", out];
      const receiptDir = path.join(work, "receipts");
      const goodTs = path.join(work, "good.ts");
      const staleTs = path.join(work, "stale.ts");
      expect(await runUserCli(args("--provision-humble", good.pkgDir, receiptDir))).toBe(0);
      expect(await runUserCli(args("--checked-humble", good.pkgDir, goodTs))).toBe(0);
      expect(await runUserCli(args("--checked-humble", stale.pkgDir, staleTs))).toBe(0);
      const bundle = await readFile(path.join(receiptDir, `${pkg}.msg.Outer.bundle.json`), "utf8");
      expect(bundle).toBe(stableJsonCompact(JSON.parse(bundle)) + "\n");
      expect(JSON.parse(bundle)).toMatchObject({
        root_type_name: rootType,
        dependency_graph: [{ from: rootType, to: childType }],
        sources: [
          { type_name: rootType, content: "Reading nested\n" },
          { type_name: childType, content: "int32 count\n" },
        ],
      });
      const receipt = JSON.parse(await readFile(path.join(receiptDir, `${pkg}.msg.Outer.native.json`), "utf8"));
      expect(receipt).toEqual({
        format: "rclweb-humble-native-topic-v1",
        bundle_sha256: sha(bundle),
        libraries: Object.fromEntries(libraries.map((lib) => [lib, sha(`fixture:int32:${lib}`)])),
      });
      expect(await readFile(goodTs, "utf8")).toContain(`"${rootType}":"${receipt.bundle_sha256}"`);
      expect(await readFile(staleTs, "utf8")).not.toContain(receipt.bundle_sha256);
      expect(await runUserCli(args("--provision-humble", good.pkgDir, receiptDir))).toBe(1);
      await rm(path.join(good.libDir, libraries.at(-1)!));
      expect(await runUserCli(args("--checked-humble", good.pkgDir, path.join(work, "missing.ts")))).toBe(1);
      await expect(readFile(path.join(work, "missing.ts"), "utf8")).rejects.toThrow();
    } finally {
      await rm(work, { recursive: true, force: true });
    }
  });

  test("checked Humble catalog identity is complete, exclusive and snapshotted", () => {
    const typeName = "checked_humble_catalog/msg/Reading";
    const identities = { [typeName]: "b".repeat(64) };
    const base = { layouts: { [typeName]: [] }, topics: new Set([typeName]), operations: {}, create: () => ({}) };
    expect(() => registerGeneratedInterfaces({ ...base, topicBundleSha: {} })).toThrow("every topic");
    expect(() => registerGeneratedInterfaces({ ...base, topicBundleSha: identities, topicRihs: {} })).toThrow("one topic identity");
    expect(() => registerGeneratedInterfaces({ ...base, topicBundleSha: { [typeName]: "a".repeat(64) } })).toThrow("invalid");
    registerGeneratedInterfaces({ ...base, topicBundleSha: identities });
    identities[typeName] = "c".repeat(64);
    expect(expectedTopicBundleSha(typeName)).toBe("b".repeat(64));
    expect(expectedTopicRihs(typeName)).toBeUndefined();
  });
});
