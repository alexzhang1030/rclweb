import { expect, test } from "bun:test";
import { CdrLeWriter } from "../src/cdr-le.ts";
import { compileDynamicTopic } from "../src/dynamic-topic-layout.ts";

const root = "rclweb_external_fixture/msg/Envelope";
const child = "rclweb_external_fixture/msg/Reading";
// Observed from Jazzy's native generated artifact for the external fixture.
const envelopeHash = "RIHS01_cbb0ea85e363dacb9c3a42b5d4e51714d1421e94d937ae9f4986197c9cbeb96e";
const staleEnvelopeHash = "RIHS01_f891d928f986fdf153160a830bf25632c178483f6b07e61526e048bf96ef90a1";
const utf8 = new TextEncoder();
const field = (name: string, type_id: number, capacity = 0, nested_type_name = "") => ({
  name, type: { type_id, capacity, string_capacity: 0, nested_type_name }, default_value: "",
});
function metadata() {
  return {
    type_description: { type_name: root, fields: [field("reading", 1, 0, child), field("vector", 59, 2)] },
    referenced_type_descriptions: [{
      type_name: child, fields: [field("label", 17), field("count", 6), field("flags", 99, 8)],
    }],
  };
}
const bytes = (description: unknown) => utf8.encode(JSON.stringify(description));
function reading(flags = new Uint8Array([3, 1, 4])) {
  const write = new CdrLeWriter();
  write.str("sensor fixture");
  write.i32(1065353216);
  write.byteSeq(flags);
  write.f64(1);
  write.f64(2);
  return write.finish();
}

test("observed native REP-2011 hash decodes a nested CDR1 layout without generated classes", async () => {
  const raw = metadata();
  const read = await compileDynamicTopic(root, envelopeHash, bytes({ type_description_msg: raw }));
  const data = read(reading());
  expect(data).toEqual({
    reading: { label: "sensor fixture", count: 1065353216, flags: new Uint8Array([3, 1, 4]) },
    vector: [1, 2],
  });
  expect(Object.getPrototypeOf(data)).toBe(null);
  expect(Object.getPrototypeOf(data!.reading)).toBe(null);
});

test("stale same-size float description and mismatching native root reject", async () => {
  const stale = metadata();
  stale.referenced_type_descriptions[0]!.fields[1]!.type.type_id = 10;
  await expect(compileDynamicTopic(root, envelopeHash, bytes(stale))).rejects.toThrow("RIHS mismatch");
  const staleReader = await compileDynamicTopic(root, staleEnvelopeHash, bytes(stale));
  expect((staleReader(reading())!.reading as { count: number }).count).toBe(1);
  await expect(compileDynamicTopic(child, envelopeHash, bytes(metadata()))).rejects.toThrow("root");
});

test("oversize, unsupported fields, absent and cyclic nested references reject", async () => {
  await expect(compileDynamicTopic(root, envelopeHash, new Uint8Array(32769))).rejects.toThrow("oversized");
  const unsupported = metadata();
  unsupported.type_description.fields[1]!.type.type_id = 12; // long double
  await expect(compileDynamicTopic(root, envelopeHash, bytes(unsupported))).rejects.toThrow("unsupported");
  const absent = metadata();
  absent.referenced_type_descriptions = [];
  await expect(compileDynamicTopic(root, envelopeHash, bytes(absent))).rejects.toThrow("missing nested");
  const cyclic = metadata();
  cyclic.referenced_type_descriptions[0]!.fields.push(field("root", 1, 0, root));
  await expect(compileDynamicTopic(root, envelopeHash, bytes(cyclic))).rejects.toThrow("cyclic");
});

test("sample decode refuses oversized sequence, malformed UTF-8, truncation and wrong endian", async () => {
  const read = await compileDynamicTopic(root, envelopeHash, bytes(metadata()));
  expect(read(reading(new Uint8Array(9)))).toBeNull();
  expect(read(reading().subarray(0, 8))).toBeNull();
  const invalid = reading();
  invalid[8] = 0xc0;
  expect(read(invalid)).toBeNull();
  const bigEndian = reading();
  bigEndian[1] = 0;
  expect(read(bigEndian)).toBeNull();
  expect(read(new Uint8Array(1024 * 1024 + 1))).toBeNull();
});
