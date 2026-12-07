import { expect, test } from "bun:test";
import { decodeGeneratedCdr, decodeNativeActionResult, encodeCatalogCdr } from "../src/cdr-le.ts";
import { createGeneratedValue, registerGeneratedInterfaces } from "../src/generated-codecs.ts";
import { decodeOpPayload, encodeOpPayload } from "../src/generated-value.ts";
import type { GeneratedLayoutField } from "../src/interfaces.generated.ts";

class Reading {
  static typeName = "external_fixture/msg/Reading";
  label = "ROS";
  count = 23n;
}
class Envelope {
  static typeName = "external_fixture/msg/Envelope";
  reading = new Reading();
  vector = [1.5, -2.25];
}
const scalar = { kind: "none" } as const;
const reading: GeneratedLayoutField[] = [
  { name: "label", kind: "str", wide: false, array: scalar },
  { name: "count", kind: "prim", prim: "int64", array: scalar },
];
const envelope: GeneratedLayoutField[] = [
  { name: "reading", kind: "named", typeName: Reading.typeName, array: scalar },
  { name: "vector", kind: "prim", prim: "float64", array: { kind: "fixed", size: 2 } },
];
const service = "external_fixture/srv/Check";
function section(name: string) {
  return class {
    static typeName = name;
    value = new Envelope();
  };
}
const names = [
  `${service}_Request`, `${service}_Response`,
];
const constructors = new Map(names.map((name) => [name, section(name)]));
const layouts = {
  [Reading.typeName]: reading,
  [Envelope.typeName]: envelope,
  ...Object.fromEntries(names.map((name) => [name,
    [{ name: "value", kind: "named", typeName: Envelope.typeName, array: scalar }]])),
};
const catalog = {
  layouts,
  topics: new Set([Envelope.typeName, Reading.typeName]),
  operations: {
    [service]: { Request: names[0]!, Response: names[1]! },
  },
  create(name: string) {
    if (name === Reading.typeName) return new Reading();
    if (name === Envelope.typeName) return new Envelope();
    const ctor = constructors.get(name);
    return ctor ? new ctor() : undefined;
  },
};

test("custom nested CDR is opt-in, strict about type/length and bounded", () => {
  expect(() => encodeCatalogCdr(Envelope.typeName, new Envelope())).toThrow("unknown generated");
  registerGeneratedInterfaces(catalog);
  registerGeneratedInterfaces(catalog); // repeated use of the same module is harmless
  const value = new Envelope();
  const cdr = encodeCatalogCdr(Envelope.typeName, value);
  const roundTrip = decodeGeneratedCdr(Envelope.typeName, cdr) as Envelope;
  expect(roundTrip).toBeInstanceOf(Envelope);
  expect(roundTrip.reading).toBeInstanceOf(Reading);
  expect(roundTrip).toEqual(value);
  expect(decodeGeneratedCdr(Envelope.typeName, cdr.subarray(0, cdr.length - 1))).toBeNull();
  expect(decodeGeneratedCdr(Envelope.typeName, new Uint8Array(1024 * 1024 + 1))).toBeNull();
  expect(() => encodeCatalogCdr(Envelope.typeName, new Reading())).toThrow("expected generated");
  value.vector.pop();
  expect(() => encodeCatalogCdr(Envelope.typeName, value)).toThrow("requires 2 items");
  expect(() => registerGeneratedInterfaces({ ...catalog })).toThrow("conflicting");
});

test("custom service sections reuse the same native CDR layout; unknown stays raw", () => {
  registerGeneratedInterfaces(catalog);
  for (const [parent, op, type] of [
    [service, "Request", names[0]!], [service, "Response", names[1]!],
  ] as const) {
    const value = catalog.create(type)!;
    const cdr = encodeOpPayload(parent, op, value);
    const decoded = decodeOpPayload(parent, op, cdr) as { value: Envelope };
    expect(decoded).toBeInstanceOf(constructors.get(type)!);
    expect(decoded.value.reading).toBeInstanceOf(Reading);
    expect(decoded).toEqual(value);
    expect(() => decodeOpPayload(parent, op, cdr.subarray(0, 5))).toThrow("invalid CDR");
  }
  const bytes = new Uint8Array([0, 1, 0, 0, 13]);
  expect(encodeOpPayload("other/srv/Unknown", "Request", bytes)).toBe(bytes);
  expect(decodeOpPayload("other/srv/Unknown", "Response", bytes)).toBe(bytes);
});

test("missing recursive dependencies reject the entire codec registration", () => {
  const orphan = "external_fixture/msg/Orphan";
  expect(() => registerGeneratedInterfaces({
    layouts: { [orphan]: [{ name: "x", kind: "named", typeName: "missing/msg/X", array: scalar }] },
    topics: new Set([orphan]),
    operations: {},
    create: () => ({}),
  })).toThrow("missing generated dependency");
  expect(createGeneratedValue(orphan)).toBeUndefined();
});


test("native action result preserves alignment and terminal status", () => {
  const typeName = "external_fixture/action/Measure_Result";
  class Result {
    static readonly typeName = typeName;
    distance = 0;
  }
  registerGeneratedInterfaces({
    layouts: { [typeName]: [{ name: "distance", kind: "prim", prim: "float64", array: scalar }] },
    topics: new Set(), operations: {},
    create: () => new Result(),
  });
  const response = new Uint8Array(20);
  response[1] = 1;
  response[4] = 4; // succeeded
  new DataView(response.buffer).setFloat64(12, 7.75, true);
  const result = decodeNativeActionResult(typeName, response) as Result;
  expect(result).toBeInstanceOf(Result);
  expect(result.distance).toBe(7.75);
  expect(() => decodeNativeActionResult(typeName, response.subarray(0, 19))).toThrow();
  response[4] = 5;
  expect(() => decodeNativeActionResult(typeName, response)).toThrow("goal canceled");
  response[4] = 6;
  expect(() => decodeNativeActionResult(typeName, response)).toThrow("goal aborted");
});
