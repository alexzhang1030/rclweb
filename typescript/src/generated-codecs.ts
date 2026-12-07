/** Opt-in generated codec catalogs. Checked topics carry an explicit installed identity. */
import {
  GENERATED_LAYOUTS, GENERATED_OP_TYPES, GENERATED_TYPE_NAMES,
  createGenerated, type GeneratedLayoutField,
} from "./interfaces.generated.ts";

export type GeneratedSections = Readonly<Partial<Record<
  "Request" | "Response" | "Goal" | "Result" | "Feedback", string
>>>;

type GeneratedInterfaceCatalog = {
  layouts: Readonly<Record<string, readonly GeneratedLayoutField[]>>;
  topics: ReadonlySet<string>;
  topicRihs?: Readonly<Record<string, string>>;
  topicBundleSha?: Readonly<Record<string, string>>;
  operations: Readonly<Record<string, GeneratedSections>>;
  create(typeName: string): object | undefined;
};

const custom = new Map<string, GeneratedInterfaceCatalog>();
const topics = new Set<string>();
const topicIdentities = new Map<string, string>();
const topicBundleIdentities = new Map<string, string>();
const DEMO_BUNDLE_SHA = "a".repeat(64);
const DEMO_RIHS = "RIHS01_" + "a".repeat(64);
const operations = new Map<string, GeneratedSections>();

/**
 * Register the catalog emitted by your generated module. Only do this for
 * the exact ROS interface package installed in the gateway's sourced prefix.
 * A checked Jazzy catalog supplies an installed ROS identity for every topic;
 * legacy catalogs supply no identity and do not negotiate schema equality.
 */
export function registerGeneratedInterfaces(catalog: GeneratedInterfaceCatalog): void {
  const entries = Object.entries(catalog.layouts);
  if (entries.length > 4096) throw new Error("generated catalog exceeds 4096 types");
  const local = new Map(entries);
  const done = new Map<string, number>();
  const visiting = new Set<string>();

  function depth(typeName: string): number {
    const prior = done.get(typeName);
    if (prior !== undefined) return prior;
    const fields = local.get(typeName) ?? generatedLayout(typeName);
    if (!fields) throw new Error(`missing generated dependency ${typeName}`);
    if (visiting.has(typeName) || visiting.size >= 32) {
      throw new Error(`recursive or too deeply nested generated interface ${typeName}`);
    }
    visiting.add(typeName);
    let d = 1;
    for (const field of fields) {
      if (field.kind === "named") d = Math.max(d, 1 + depth(field.typeName));
    }
    visiting.delete(typeName);
    if (d > 32) throw new Error(`too deeply nested generated interface ${typeName}`);
    done.set(typeName, d);
    return d;
  }

  for (const [name, layout] of entries) {
    if (GENERATED_TYPE_NAMES.has(name) || (custom.has(name) && custom.get(name) !== catalog)) {
      throw new Error(`conflicting generated codec for ${name}`);
    }
    if (layout.length > 1024) throw new Error(`too many fields in generated interface ${name}`);
    depth(name);
  }
  for (const topic of catalog.topics) {
    if (!topic.includes("/msg/") || !local.has(topic)) {
      throw new Error(`missing generated topic layout ${topic}`);
    }
  }
  if (catalog.topicRihs && catalog.topicBundleSha) {
    throw new Error("checked catalog must declare one topic identity scheme");
  }
  const bundleEntries = Object.entries(catalog.topicBundleSha ?? {});
  if (catalog.topicBundleSha && (bundleEntries.length === 0 || bundleEntries.length !== catalog.topics.size)) {
    throw new Error("checked Humble catalog requires a deployed bundle digest for every topic");
  }
  for (const [topic, hash] of bundleEntries) {
    const existing = topicBundleIdentities.get(topic);
    if (!catalog.topics.has(topic) || !/^[0-9a-f]{64}$/.test(hash) || hash === DEMO_BUNDLE_SHA
      || (existing !== undefined && existing !== hash)) {
      throw new Error(`invalid or conflicting deployed Humble topic identity ${topic}`);
    }
  }
  const identityEntries = Object.entries(catalog.topicRihs ?? {});
  if (catalog.topicRihs && identityEntries.length !== catalog.topics.size) {
    throw new Error("checked Jazzy catalog requires an installed RIHS for every topic");
  }
  for (const [topic, hash] of identityEntries) {
    const existing = topicIdentities.get(topic);
    if (!catalog.topics.has(topic) || !/^RIHS01_[0-9a-f]{64}$/.test(hash) || hash === DEMO_RIHS
      || (existing !== undefined && existing !== hash)) {
      throw new Error(`invalid or conflicting installed Jazzy topic identity ${topic}`);
    }
  }
  for (const [parent, sections] of Object.entries(catalog.operations)) {
    if (Object.hasOwn(GENERATED_OP_TYPES, parent) ||
        (operations.has(parent) && operations.get(parent) !== sections)) {
      throw new Error(`conflicting generated operation codec for ${parent}`);
    }
    const required = parent.includes("/srv/") ? ["Request", "Response"] as const
      : parent.includes("/action/") ? ["Goal", "Result", "Feedback"] as const
      : [];
    if (!required.length || required.some((key) => !local.has(sections[key] ?? ""))) {
      throw new Error(`missing generated operation layout for ${parent}`);
    }
  }
  for (const [name] of entries) custom.set(name, catalog);
  for (const topic of catalog.topics) topics.add(topic);
  for (const [name, hash] of identityEntries) topicIdentities.set(name, hash);
  for (const [name, hash] of bundleEntries) topicBundleIdentities.set(name, hash);
  for (const [parent, sections] of Object.entries(catalog.operations)) operations.set(parent, sections);
}

export function expectedTopicRihs(typeName: string): string | undefined {
  return topicIdentities.get(typeName);
}

export function expectedTopicBundleSha(typeName: string): string | undefined {
  return topicBundleIdentities.get(typeName);
}

export function hasCustomTopic(typeName: string): boolean {
  return topics.has(typeName);
}

export function hasCustomCodec(typeName: string): boolean {
  return custom.has(typeName);
}

export function generatedLayout(typeName: string): readonly GeneratedLayoutField[] | undefined {
  const layouts = custom.get(typeName)?.layouts ?? GENERATED_LAYOUTS;
  return Object.hasOwn(layouts, typeName) ? layouts[typeName] : undefined;
}

export function createGeneratedValue(typeName: string): object | undefined {
  const catalog = custom.get(typeName);
  return catalog ? catalog.create(typeName) : createGenerated(typeName);
}

export function sectionsFor(typeName: string): (GeneratedSections) | undefined {
  return operations.get(typeName)
    ?? (Object.hasOwn(GENERATED_OP_TYPES, typeName) ? GENERATED_OP_TYPES[typeName] : undefined);
}
