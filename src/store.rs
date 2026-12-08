//! Storing records and following the links between them.
//!
//! A [`Store`] keeps the text of records, found by their keys; bruce-db implements it, and [`MemoryStore`] keeps
//! records in memory, e.g. for tests. A [`CachedStore`] wraps a store with a cache, and is what generated code uses:
//! `record.store(&store)` writes a record and gives it back stored, as a `StoredFoo`, whose link methods read the
//! records it links to, e.g. `stored.payload().sponsor().await`.
//!
//! A record is found by a [`Key`]: one of its fields which some link in the schema names, e.g. `objectId`, its value,
//! and the scope the value is unique in, which is the interface the record's type implements, or the type itself.
//!
//! The cache holds weak references only, so it never keeps a record alive: a record stays in memory while the
//! application holds it, and two reads of the same key while it does give the same record. Storing a record replaces
//! what the cache holds under its keys, so a new version is found from then on, while those holding the old one keep
//! it. The store checks each record's type when it reads it, as reading the record's JSON does.

use std::any::Any;
use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::ops::Deref;
use std::pin::Pin;
use std::sync::{Arc, Mutex, Weak};
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, Thread};

use serde::de::DeserializeOwned;
use serde::Serialize;

use crate::record::Loaded;

/// What a [`Store`]'s methods return: a future which can be sent between threads, so that an `Arc<dyn Store>` can be
/// held anywhere, with no particular async runtime.
pub type StoreFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, StoreError>> + Send + 'a>>;

/// What a record is found by: a field of it which a link names, and that field's value.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Key {
    /// What the value is unique in: the interface the record's type implements, or the type itself, by its schema name.
    pub scope: &'static str,
    /// The key field's schema name, e.g. `objectId`.
    pub field: &'static str,
    /// The value as JSON text, e.g. `"00000000000000000ZJ70000058"` with its quotes.
    pub value: String,
}

impl Key {
    /// The key whose value is `value`, written as JSON.
    pub fn new(scope: &'static str, field: &'static str, value: &impl Serialize) -> Result<Key, StoreError> {
        Ok(Key {
            scope,
            field,
            value: serde_json::to_string(value).map_err(StoreError::Write)?,
        })
    }
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{} = {}", self.scope, self.field, self.value)
    }
}

/// Why a store could not read or write a record.
#[derive(Debug)]
pub enum StoreError {
    /// No record has this key: a link to a record the store does not have.
    NotFound(Key),
    /// The record found under a key could not be read as the type wanted, e.g. because it is of another type.
    Read { key: Key, error: serde_json::Error },
    /// The store gave a record under a key which the record does not have.
    WrongRecord(Key),
    /// A record, or a key, could not be written as JSON.
    Write(serde_json::Error),
    /// The store itself failed.
    Store(Box<dyn std::error::Error + Send + Sync>),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StoreError::NotFound(key) => write!(f, "no record has {}", key),
            StoreError::Read { key, .. } => write!(f, "the record with {} could not be read", key),
            StoreError::WrongRecord(key) => write!(f, "the store gave a record without {} for it", key),
            StoreError::Write(_) => write!(f, "a record could not be written as JSON"),
            StoreError::Store(_) => write!(f, "the store failed"),
        }
    }
}

impl std::error::Error for StoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            StoreError::Read { error, .. } | StoreError::Write(error) => Some(error),
            StoreError::Store(error) => Some(error.as_ref()),
            StoreError::NotFound(_) | StoreError::WrongRecord(_) => None,
        }
    }
}

/// Where records are kept, as text, found by their keys. bruce-db implements it; [`MemoryStore`] is one in memory.
pub trait Store: Send + Sync {
    /// The text of the record with `key`, or `None` if there is none.
    fn get<'a>(&'a self, key: &'a Key) -> StoreFuture<'a, Option<Arc<str>>>;

    /// Keeps a record's text under each of its keys, replacing any record they had.
    fn put<'a>(&'a self, keys: &'a [Key], text: Arc<str>) -> StoreFuture<'a, ()>;
}

/// A store which keeps records in memory, e.g. for tests.
#[derive(Debug, Default)]
pub struct MemoryStore {
    records: Mutex<HashMap<Key, Arc<str>>>,
}

impl MemoryStore {
    /// An empty store.
    pub fn new() -> MemoryStore {
        MemoryStore::default()
    }

    /// How many keys the store holds records under.
    pub fn len(&self) -> usize {
        lock(&self.records).len()
    }

    /// Whether the store is empty.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl Store for MemoryStore {
    fn get<'a>(&'a self, key: &'a Key) -> StoreFuture<'a, Option<Arc<str>>> {
        let text = lock(&self.records).get(key).cloned();
        Box::pin(async move { Ok(text) })
    }

    fn put<'a>(&'a self, keys: &'a [Key], text: Arc<str>) -> StoreFuture<'a, ()> {
        let mut records = lock(&self.records);
        for key in keys {
            records.insert(key.clone(), text.clone());
        }
        Box::pin(async { Ok(()) })
    }
}

/// A record type, or interface, which can be stored: one which some link in the schema links to, which gives it a key.
/// Generated code implements it.
pub trait Storable: Serialize + DeserializeOwned + Send + Sync + 'static {
    /// The record stored: for a record type, an `Arc` of its `StoredFoo`; for an interface, an enum of those.
    type Stored: Clone + Send + Sync + 'static;

    /// The keys the record is found by.
    fn keys(&self) -> Result<Vec<Key>, StoreError>;

    /// The record read from a store, with the store.
    fn wrap(loaded: Loaded<Self>, store: Arc<CachedStore>) -> Self::Stored;

    /// What the cache holds for the stored record.
    fn cache_entry(stored: &Self::Stored) -> Arc<dyn Any + Send + Sync>;

    /// The stored record a cache entry holds, if it is of this type.
    fn from_cache(entry: Arc<dyn Any + Send + Sync>) -> Option<Self::Stored>;
}

/// A [`Store`] with a cache of the records read from it and written to it, which generated code reads and writes
/// through. It is shared as an `Arc`, which each stored record holds, to follow its links.
pub struct CachedStore {
    store: Arc<dyn Store>,
    cache: Mutex<Cache>,
}

/// The cache: weak references to stored records, by their keys.
#[derive(Default)]
struct Cache {
    entries: HashMap<Key, Weak<dyn Any + Send + Sync>>,
    /// How many entries there were after the last pruning, so that the dead ones are pruned once the cache has doubled.
    pruned_at: usize,
}

impl CachedStore {
    /// A cache in front of `store`.
    pub fn new(store: impl Store + 'static) -> Arc<CachedStore> {
        CachedStore::of(Arc::new(store))
    }

    /// A cache in front of a store which is shared.
    pub fn of(store: Arc<dyn Store>) -> Arc<CachedStore> {
        Arc::new(CachedStore {
            store,
            cache: Mutex::new(Cache::default()),
        })
    }

    /// The store behind the cache.
    pub fn store(&self) -> &Arc<dyn Store> {
        &self.store
    }

    /// The record of type `T` with `key`, from the cache while anything holds it, and otherwise read from the store,
    /// which checks its type.
    pub async fn load<T: Storable>(self: &Arc<Self>, key: Key) -> Result<T::Stored, StoreError> {
        if let Some(stored) = self.cached::<T>(&key) {
            return Ok(stored);
        }
        let text = self
            .store
            .get(&key)
            .await?
            .ok_or_else(|| StoreError::NotFound(key.clone()))?;
        let loaded = Loaded::<T>::parse(text).map_err(|error| StoreError::Read {
            key: key.clone(),
            error,
        })?;
        let keys = loaded.keys()?;
        if !keys.contains(&key) {
            return Err(StoreError::WrongRecord(key));
        }
        let stored = T::wrap(loaded, self.clone());
        self.remember(&keys, T::cache_entry(&stored));
        Ok(stored)
    }

    /// The record of type `T` with `key` if the cache has it, without reading the store.
    pub fn cached<T: Storable>(&self, key: &Key) -> Option<T::Stored> {
        let entry = lock(&self.cache).entries.get(key)?.upgrade()?;
        T::from_cache(entry)
    }

    /// Writes a record to the store, and gives it back stored, read from the text written so that its strings share it.
    pub async fn save<T: Storable>(self: &Arc<Self>, record: &T) -> Result<T::Stored, StoreError> {
        let text: Arc<str> = serde_json::to_string(record).map_err(StoreError::Write)?.into();
        let keys = record.keys()?;
        self.store.put(&keys, text.clone()).await?;
        let loaded = Loaded::<T>::parse(text).map_err(|error| StoreError::Read {
            key: keys[0].clone(),
            error,
        })?;
        let stored = T::wrap(loaded, self.clone());
        self.remember(&keys, T::cache_entry(&stored));
        Ok(stored)
    }

    /// Puts a stored record in the cache under its keys, replacing what was there.
    fn remember(&self, keys: &[Key], entry: Arc<dyn Any + Send + Sync>) {
        let mut cache = lock(&self.cache);
        for key in keys {
            cache.entries.insert(key.clone(), Arc::downgrade(&entry));
        }
        if cache.entries.len() > 2 * cache.pruned_at.max(64) {
            cache.entries.retain(|_, entry| entry.strong_count() > 0);
            cache.pruned_at = cache.entries.len();
        }
    }
}

impl fmt::Debug for CachedStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CachedStore")
            .field("cached", &lock(&self.cache).entries.len())
            .finish_non_exhaustive()
    }
}

/// What a generated `StoredFoo` holds: a whole record read from a store, or a part of one, which it borrows.
#[derive(Debug)]
pub enum Held<'a, T> {
    /// A record read from a store, with its text.
    Loaded(Loaded<T>),
    /// A part of a stored record.
    Part(&'a T),
}

impl<T> Held<'_, T> {
    /// The record, or part.
    pub fn get(&self) -> &T {
        match self {
            Held::Loaded(loaded) => loaded.value(),
            Held::Part(part) => part,
        }
    }

    /// The text a whole record was read from, or `None` for a part.
    pub fn source(&self) -> Option<&str> {
        match self {
            Held::Loaded(loaded) => Some(loaded.source()),
            Held::Part(_) => None,
        }
    }
}

impl<T> Deref for Held<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        self.get()
    }
}

/// Runs a future to its end on this thread, for code with no async runtime, e.g. `block_on(record.store(&store))`.
pub fn block_on<F: Future>(future: F) -> F::Output {
    /// Wakes the thread which is waiting for the future.
    struct ThreadWaker(Thread);

    impl Wake for ThreadWaker {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }

    let mut future = std::pin::pin!(future);
    let waker = Waker::from(Arc::new(ThreadWaker(thread::current())));
    let mut context = Context::from_waker(&waker);
    loop {
        match future.as_mut().poll(&mut context) {
            Poll::Ready(output) => return output,
            Poll::Pending => thread::park(),
        }
    }
}

/// Locks a mutex, carrying on if a thread panicked while holding it: what it guards is a map, never left half changed.
fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}
