/**
 * IndexedDB persistence for locally loaded ROMs, auto-saved state, and named save slots.
 * All data remains strictly on the user's device.
 */

const DB_NAME = "sh7305-calculator";
const DB_VERSION = 2;
const STORE = "state";
const SLOTS_STORE = "slots";

let dbPromise: Promise<IDBDatabase> | null = null;

function openDb(): Promise<IDBDatabase> {
  if (dbPromise) return dbPromise;
  dbPromise = new Promise((resolve, reject) => {
    const req = indexedDB.open(DB_NAME, DB_VERSION);
    req.onupgradeneeded = () => {
      const db = req.result;
      if (!db.objectStoreNames.contains(STORE)) {
        db.createObjectStore(STORE);
      }
      if (!db.objectStoreNames.contains(SLOTS_STORE)) {
        db.createObjectStore(SLOTS_STORE, { keyPath: "id" });
      }
    };
    req.onsuccess = () => {
      const db = req.result;
      db.onclose = () => {
        dbPromise = null;
      };
      db.onversionchange = () => {
        db.close();
        dbPromise = null;
      };
      resolve(db);
    };
    req.onerror = () => {
      dbPromise = null;
      reject(req.error);
    };
  });
  return dbPromise;
}

async function runWriteTx(mutate: (store: IDBObjectStore) => void): Promise<void> {
  const db = await openDb();
  return new Promise((resolve, reject) => {
    const tx = db.transaction(STORE, "readwrite");
    mutate(tx.objectStore(STORE));
    tx.oncomplete = () => resolve();
    tx.onerror = () => reject(tx.error);
    tx.onabort = () => reject(tx.error ?? new Error("IndexedDB transaction aborted"));
  });
}

async function getBlob<T>(key: string): Promise<T | null> {
  const db = await openDb();
  return new Promise((resolve, reject) => {
    const tx = db.transaction(STORE, "readonly");
    const req = tx.objectStore(STORE).get(key);
    req.onsuccess = () => resolve((req.result as T | undefined) ?? null);
    req.onerror = () => reject(req.error);
  });
}

export interface StoredRom {
  name: string;
  bytes: Uint8Array;
}

export interface StoredHleSession {
  name: string;
  label: string;
  g1a: Uint8Array;
  flash: Uint8Array;
  state: Uint8Array;
}

export interface SaveSlot {
  id: string;
  name: string;
  savedAt: number;
  romName: string;
  state: Uint8Array;
  thumbnail?: string;
}

/** Atomically replaces the stored ROM and clears any stale savestate/RAM/HLE snapshot. */
export async function replaceRom(name: string, bytes: Uint8Array): Promise<void> {
  await runWriteTx((store) => {
    store.delete("state");
    store.delete("ram");
    store.delete("hle");
    store.put({ name, bytes } satisfies StoredRom, "rom");
  });
}

/** Atomically persists an HLE `.g1a` session (used when no user Casio ROM is stored). */
export async function saveHleSession(session: StoredHleSession): Promise<void> {
  await runWriteTx((store) => {
    store.put(session, "hle");
  });
}

export async function loadHleSession(): Promise<StoredHleSession | null> {
  return getBlob<StoredHleSession>("hle");
}

export async function clearHleSession(): Promise<void> {
  await runWriteTx((store) => {
    store.delete("hle");
  });
}

/** Atomically persists a savestate and, when dirty, the matching NOR flash image. */
export async function saveSnapshot(state: Uint8Array, rom?: StoredRom): Promise<void> {
  await runWriteTx((store) => {
    store.put(state, "state");
    if (rom) {
      store.put(rom, "rom");
    }
  });
}

export async function loadSavedRom(): Promise<StoredRom | null> {
  return getBlob<StoredRom>("rom");
}

export async function loadSavedRam(): Promise<Uint8Array | null> {
  return getBlob<Uint8Array>("ram");
}

export async function loadSavedState(): Promise<Uint8Array | null> {
  return getBlob<Uint8Array>("state");
}

export async function clearSavedState(): Promise<void> {
  await runWriteTx((store) => {
    store.delete("state");
    store.delete("ram");
  });
}

export async function clearAllSaved(): Promise<void> {
  const db = await openDb();
  return new Promise((resolve, reject) => {
    const tx = db.transaction([STORE, SLOTS_STORE], "readwrite");
    tx.objectStore(STORE).clear();
    tx.objectStore(SLOTS_STORE).clear();
    tx.oncomplete = () => resolve();
    tx.onerror = () => reject(tx.error);
    tx.onabort = () => reject(tx.error ?? new Error("IndexedDB transaction aborted"));
  });
}

export async function listSaveSlots(): Promise<SaveSlot[]> {
  const db = await openDb();
  return new Promise((resolve, reject) => {
    const tx = db.transaction(SLOTS_STORE, "readonly");
    const req = tx.objectStore(SLOTS_STORE).getAll();
    req.onsuccess = () => {
      const slots = (req.result as SaveSlot[] | undefined) ?? [];
      slots.sort((a, b) => b.savedAt - a.savedAt);
      resolve(slots);
    };
    req.onerror = () => reject(req.error);
  });
}

export async function putSaveSlot(slot: SaveSlot): Promise<void> {
  const db = await openDb();
  return new Promise((resolve, reject) => {
    const tx = db.transaction(SLOTS_STORE, "readwrite");
    tx.objectStore(SLOTS_STORE).put(slot);
    tx.oncomplete = () => resolve();
    tx.onerror = () => reject(tx.error);
    tx.onabort = () => reject(tx.error ?? new Error("IndexedDB transaction aborted"));
  });
}

export async function deleteSaveSlot(id: string): Promise<void> {
  const db = await openDb();
  return new Promise((resolve, reject) => {
    const tx = db.transaction(SLOTS_STORE, "readwrite");
    tx.objectStore(SLOTS_STORE).delete(id);
    tx.oncomplete = () => resolve();
    tx.onerror = () => reject(tx.error);
    tx.onabort = () => reject(tx.error ?? new Error("IndexedDB transaction aborted"));
  });
}
