/**
 * IndexedDB persistence for locally loaded ROMs and RAM snapshots.
 * All data remains strictly on the user's device.
 */

const DB_NAME = "sh7305-calculator";
const DB_VERSION = 1;
const STORE = "state";

function openDb(): Promise<IDBDatabase> {
  return new Promise((resolve, reject) => {
    const req = indexedDB.open(DB_NAME, DB_VERSION);
    req.onupgradeneeded = () => {
      const db = req.result;
      if (!db.objectStoreNames.contains(STORE)) {
        db.createObjectStore(STORE);
      }
    };
    req.onsuccess = () => resolve(req.result);
    req.onerror = () => reject(req.error);
  });
}

async function putBlob(key: string, value: unknown): Promise<void> {
  const db = await openDb();
  return new Promise((resolve, reject) => {
    const tx = db.transaction(STORE, "readwrite");
    tx.objectStore(STORE).put(value, key);
    tx.oncomplete = () => resolve();
    tx.onerror = () => reject(tx.error);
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

export async function saveRom(name: string, bytes: Uint8Array): Promise<void> {
  await putBlob("rom", { name, bytes } satisfies StoredRom);
}

export async function loadSavedRom(): Promise<StoredRom | null> {
  return getBlob<StoredRom>("rom");
}

export async function saveRam(bytes: Uint8Array): Promise<void> {
  await putBlob("ram", bytes);
}

export async function loadSavedRam(): Promise<Uint8Array | null> {
  return getBlob<Uint8Array>("ram");
}

export async function saveState(bytes: Uint8Array): Promise<void> {
  await putBlob("state", bytes);
}

export async function loadSavedState(): Promise<Uint8Array | null> {
  return getBlob<Uint8Array>("state");
}

export async function clearSavedState(): Promise<void> {
  const db = await openDb();
  return new Promise((resolve, reject) => {
    const tx = db.transaction(STORE, "readwrite");
    tx.objectStore(STORE).delete("state");
    tx.objectStore(STORE).delete("ram");
    tx.oncomplete = () => resolve();
    tx.onerror = () => reject(tx.error);
  });
}

export async function clearAllSaved(): Promise<void> {
  const db = await openDb();
  return new Promise((resolve, reject) => {
    const tx = db.transaction(STORE, "readwrite");
    tx.objectStore(STORE).clear();
    tx.oncomplete = () => resolve();
    tx.onerror = () => reject(tx.error);
  });
}
