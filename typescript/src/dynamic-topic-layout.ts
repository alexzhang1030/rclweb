/** Bounded, data-only Jazzy type-description → CDR reader for discovered topics. */
import { CdrLeReader } from "./cdr-le.ts";

export type DynamicTopicDecoder = (cdr: Uint8Array) => Record<string, unknown> | null;

const MAX_DESCRIPTION = 32 * 1024;
const MAX_CDR = 1024 * 1024;
const MAX_TYPES = 32;
const MAX_DEPTH = 16;
const MAX_FIELDS = 512;
const MAX_ITEMS = 16_384;
const MAX_STRING = 65_536;
const text = new TextDecoder("utf-8", { fatal: true });
const msgName = /^[a-z][a-z0-9_]*\/msg\/[A-Z][A-Za-z0-9_]*$/;
const fieldName = /^[a-z][a-z0-9_]*$/;
const rihs = /^RIHS01_[a-f0-9]{64}$/;

type Field = {
  name: string;
  type: { type_id: number; capacity: number; string_capacity: number; nested_type_name: string };
};
type Description = { type_name: string; fields: Field[] };
type Hashable = string | number | Hashable[] | { [key: string]: Hashable };
type Budget = { remaining: number };
type Read = (reader: CdrLeReader, budget: Budget) => unknown;

const readers = new Map<number, (reader: CdrLeReader) => unknown>([
  [2, (r) => r.i8()], [3, (r) => r.u8()], [4, (r) => r.i16()], [5, (r) => r.u16()],
  [6, (r) => r.i32()], [7, (r) => r.u32()], [8, (r) => r.i64()], [9, (r) => r.u64()],
  [10, (r) => r.f32()], [11, (r) => r.f64()], [15, (r) => r.bool()], [16, (r) => r.u8()],
]);

function invalid(message: string): never { throw new Error(`dynamic ROS topic: ${message}`); }
function object(value: unknown): Record<string, unknown> {
  if (value === null || typeof value !== "object" || Array.isArray(value)) invalid("invalid description object");
  return value as Record<string, unknown>;
}
function integer(value: unknown, max: number): number {
  if (typeof value !== "number" || !Number.isSafeInteger(value) || value < 0 || value > max) {
    invalid("description bound is unsupported");
  }
  return value;
}
function rosName(value: unknown): string {
  if (typeof value !== "string" || value.length > 256 || !msgName.test(value)) invalid("invalid topic type name");
  return value;
}

// Jazzy REP-2011 JSON: fixed field ordering, Python separators, no defaults.
function rihsJson(value: Hashable): string {
  if (typeof value !== "object") return JSON.stringify(value);
  if (Array.isArray(value)) return `[${value.map(rihsJson).join(", ")}]`;
  return `{${Object.entries(value).map(([key, field]) => `${JSON.stringify(key)}: ${rihsJson(field)}`).join(", ")}}`;
}
function parseDescription(input: unknown, fieldsLeft: Budget): Description {
  const owner = object(input);
  const ownerName = rosName(owner.type_name);
  const values = owner.fields;
  if (!Array.isArray(values) || values.length > fieldsLeft.remaining) invalid("too many fields");
  fieldsLeft.remaining -= values.length;
  const seen = new Set<string>();
  const fields = values.map((value): Field => {
    const field = object(value);
    const name = field.name;
    if (typeof name !== "string" || name.length > 128 || !fieldName.test(name) || seen.has(name)) {
      invalid("invalid or duplicate field name");
    }
    seen.add(name);
    const type = object(field.type);
    const id = integer(type.type_id, 192);
    const container = Math.floor((id - 1) / 48);
    const scalarId = id - 48 * container;
    if (id === 0 || (scalarId !== 1 && !readers.has(scalarId) && ![17, 18, 21, 22].includes(scalarId))) {
      invalid("unsupported field type");
    }
    const capacity = integer(type.capacity, MAX_ITEMS);
    const stringCapacity = integer(type.string_capacity, MAX_STRING);
    if ((container === 1 || container === 2 ? capacity === 0 : capacity !== 0)
      || (scalarId === 21 || scalarId === 22 ? stringCapacity === 0 : stringCapacity !== 0)) {
      invalid("inconsistent type bounds");
    }
    const nested = scalarId === 1 ? rosName(type.nested_type_name) : type.nested_type_name;
    if (typeof nested !== "string" || (scalarId !== 1 && nested !== "")) invalid("unexpected nested type");
    return { name, type: { type_id: id, capacity, string_capacity: stringCapacity, nested_type_name: nested } };
  });
  return { type_name: ownerName, fields };
}

function spend(budget: Budget, count: number): void {
  if (count > budget.remaining) invalid("sample exceeds element budget");
  budget.remaining -= count;
}

/** Validates the exact claimed installed RIHS before returning a decoder. No code generation. */
export async function compileDynamicTopic(
  typeName: string, expectedRihs: string, bytes: Uint8Array,
): Promise<DynamicTopicDecoder> {
  if (!rihs.test(expectedRihs) || expectedRihs === "RIHS01_" + "a".repeat(64)
    || bytes.length === 0 || bytes.length > MAX_DESCRIPTION) invalid("invalid or oversized type identity");
  rosName(typeName);
  const data = object(JSON.parse(text.decode(bytes)));
  const payload = data.type_description_msg === undefined ? data : object(data.type_description_msg);
  const refs = payload.referenced_type_descriptions;
  if (!Array.isArray(refs) || refs.length >= MAX_TYPES) invalid("too many nested type descriptions");
  const budget = { remaining: MAX_FIELDS };
  const root = parseDescription(payload.type_description, budget);
  if (root.type_name !== typeName) invalid("description root does not match topic type");
  const referenced = refs.map((value) => parseDescription(value, budget));
  if (referenced.some((ref, i) => i > 0 && referenced[i - 1]!.type_name >= ref.type_name)) {
    invalid("nested descriptions must be in canonical order");
  }
  const owners = new Map([[typeName, root]]);
  for (const child of referenced) {
    if (owners.has(child.type_name)) invalid("duplicate type description");
    owners.set(child.type_name, child);
  }
  const compiled = new Map<string, { read: Read; depth: number }>();
  const visiting = new Set<string>();
  function compile(type: string): { read: Read; depth: number } {
    if (visiting.has(type) || visiting.size >= MAX_DEPTH) invalid("cyclic or too-deep type description");
    const prior = compiled.get(type);
    if (prior) return prior;
    const owner = owners.get(type);
    if (!owner) invalid("missing nested type description");
    visiting.add(type);
    let depth = 1;
    const instructions = owner.fields.map(({ name, type }): { name: string; read: Read } => {
      const container = Math.floor((type.type_id - 1) / 48);
      const id = type.type_id - container * 48;
      let field: Read;
      if (id === 1) {
        const child = compile(type.nested_type_name);
        depth = Math.max(depth, child.depth + 1);
        field = child.read;
      } else if (id === 17 || id === 21) {
        field = (r) => r.strictStr(type.string_capacity || MAX_STRING);
      } else if (id === 18 || id === 22) {
        field = (r) => r.wstring(type.string_capacity || MAX_STRING);
      } else {
        field = readers.get(id)!;
      }
      if (container === 0) return { name, read: field };
      return { name, read(r, budget) {
        const length = container === 1 ? type.capacity : r.u32();
        if (container === 2 && length > type.capacity) invalid("sample exceeds sequence bound");
        spend(budget, length);
        const result = id === 3 || id === 16 ? new Uint8Array(length) : new Array<unknown>(length);
        for (let i = 0; i < length; i++) (result as { [key: number]: unknown })[i] = field(r, budget);
        return result;
      } };
    });
    visiting.delete(type);
    if (depth > MAX_DEPTH) invalid("type description exceeds depth budget");
    const result = { depth, read(r: CdrLeReader, budget: Budget) {
      spend(budget, instructions.length + 1);
      const record: Record<string, unknown> = Object.create(null);
      for (const { name, read } of instructions) record[name] = read(r, budget);
      return record;
    } };
    compiled.set(type, result);
    return result;
  }
  const reader = compile(typeName);
  if (compiled.size !== owners.size) invalid("unreachable nested type description");
  const canonical = rihsJson({ type_description: root, referenced_type_descriptions: referenced });
  const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(canonical)));
  const actualRihs = "RIHS01_" + Array.from(digest, (byte) => byte.toString(16).padStart(2, "0")).join("");
  if (actualRihs !== expectedRihs) invalid("installed type description RIHS mismatch");
  return (cdr) => {
    if (cdr.length > MAX_CDR || cdr.length < 4 || cdr[0] !== 0 || cdr[1] !== 1) return null;
    try {
      const r = new CdrLeReader(cdr);
      const value = reader.read(r, { remaining: MAX_ITEMS }) as Record<string, unknown>;
      return r.remaining() >= 0 && r.remaining() <= 3 ? value : null;
    } catch {
      return null;
    }
  };
}
