import { sharedWeb } from "./web-link.js";
// Lightweight, fail-safe IndexedDB cache scoped per host/origin so contexts,
// workspace lists, catalog metadata and provider models load instantaneously
// without redundant WebRTC / Direct TLS round-trips.
const DB_NAME = "ace-local-cache-v1";
const STORE = "kv";
const DB_VERSION = 1;

let dbPromise = null;
const pendingWrites = new Map();

function hostScope() {
  try {
    if (window.AceDirect?.host) return "direct:" + window.AceDirect.host();
  } catch {}
  return "origin:" + (location.origin || "local");
}

function scopedKey(key) {
  return hostScope() + "::" + key;
}

function openDb() {
  // The shared origin must never persist transcripts or workspace metadata.
  // Local drafts and the device key have their own per-pairing storage.
  if (sharedWeb) return Promise.resolve(null);
  if (dbPromise) return dbPromise;
  if (typeof indexedDB === "undefined") {
    dbPromise = Promise.resolve(null);
    return dbPromise;
  }
  dbPromise = new Promise((resolve) => {
    try {
      const req = indexedDB.open(DB_NAME, DB_VERSION);
      req.onupgradeneeded = () => {
        const db = req.result;
        if (!db.objectStoreNames.contains(STORE)) {
          const store = db.createObjectStore(STORE, { keyPath: "key" });
          store.createIndex("group_touched", ["scope", "group", "touchedAt"]);
        }
      };
      req.onsuccess = () => {
        const db = req.result;
        db.onversionchange = () => {
          db.close();
          dbPromise = null;
        };
        resolve(db);
      };
      req.onerror = () => resolve(null);
      req.onblocked = () => resolve(null);
    } catch {
      resolve(null);
    }
  });
  return dbPromise;
}

export async function cacheGet(key) {
  const full = scopedKey(key);
  if (pendingWrites.has(full)) return pendingWrites.get(full).value;
  const db = await openDb();
  if (!db) return null;
  return new Promise((resolve) => {
    try {
      const tx = db.transaction(STORE, "readonly");
      const req = tx.objectStore(STORE).get(full);
      req.onsuccess = () => resolve(req.result?.value ?? null);
      req.onerror = () => resolve(null);
    } catch {
      resolve(null);
    }
  });
}

async function flushWrite(full) {
  const entry = pendingWrites.get(full);
  if (!entry) return;
  pendingWrites.delete(full);
  const db = await openDb();
  if (!db) return;
  const scope = hostScope();
  const record = {
    key: full,
    scope,
    group: entry.group,
    touchedAt: Date.now(),
    value: entry.value,
  };
  await new Promise((resolve) => {
    try {
      const tx = db.transaction(STORE, "readwrite");
      const store = tx.objectStore(STORE);
      store.put(record);
      if (entry.maxGroupItems > 0) {
        const idx = store.index("group_touched");
        const range = IDBKeyRange.bound([scope, entry.group, 0], [scope, entry.group, Number.MAX_SAFE_INTEGER]);
        const keysReq = idx.getAllKeys(range);
        keysReq.onsuccess = () => {
          const keys = keysReq.result || [];
          const excess = keys.length - entry.maxGroupItems;
          for (let i = 0; i < excess; i++) store.delete(keys[i]);
        };
      }
      tx.oncomplete = () => resolve();
      tx.onerror = () => resolve();
      tx.onabort = () => resolve();
    } catch {
      resolve();
    }
  });
}

export function cacheSet(key, value, { group = "meta", maxGroupItems = 0, delayMs = 40 } = {}) {
  if (sharedWeb) return;
  const full = scopedKey(key);
  const existing = pendingWrites.get(full);
  if (existing) clearTimeout(existing.timer);
  const entry = {
    value,
    group,
    maxGroupItems,
    timer: setTimeout(() => {
      flushWrite(full).catch(() => {});
    }, delayMs),
  };
  pendingWrites.set(full, entry);
}

export async function cacheDelete(key) {
  const full = scopedKey(key);
  const existing = pendingWrites.get(full);
  if (existing) {
    clearTimeout(existing.timer);
    pendingWrites.delete(full);
  }
  const db = await openDb();
  if (!db) return;
  await new Promise((resolve) => {
    try {
      const tx = db.transaction(STORE, "readwrite");
      tx.objectStore(STORE).delete(full);
      tx.oncomplete = () => resolve();
      tx.onerror = () => resolve();
      tx.onabort = () => resolve();
    } catch {
      resolve();
    }
  });
}

export async function cacheClearGroup(group) {
  const scope = hostScope();
  for (const [full, entry] of pendingWrites) {
    if (entry.group === group && full.startsWith(scope + "::")) {
      clearTimeout(entry.timer);
      pendingWrites.delete(full);
    }
  }
  const db = await openDb();
  if (!db) return;
  await new Promise((resolve) => {
    try {
      const tx = db.transaction(STORE, "readwrite");
      const store = tx.objectStore(STORE);
      const idx = store.index("group_touched");
      const range = IDBKeyRange.bound([scope, group, 0], [scope, group, Number.MAX_SAFE_INTEGER]);
      const keysReq = idx.getAllKeys(range);
      keysReq.onsuccess = () => {
        for (const k of keysReq.result || []) store.delete(k);
      };
      tx.oncomplete = () => resolve();
      tx.onerror = () => resolve();
      tx.onabort = () => resolve();
    } catch {
      resolve();
    }
  });
}
