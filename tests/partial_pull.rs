#![cfg(unix)]
//! Partial pulls: of a zstd:chunked layer, only the files that are not stored yet are
//! downloaded, and the layer that is stored is the one a full pull stores.
mod common;
use common::registry::{FakeRegistry, Ranges, TarEntry, TestImage, layer, sha256};
use podbag::image::registry::Registry;
use podbag::store::{FreezeBudget, FreezeSelect, Progress, Store};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

/// Bytes that zstd cannot shrink, the same for the same seed.
fn noise(seed: u64, len: usize) -> Vec<u8> {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 24) as u8
        })
        .collect()
}

fn image(layers: Vec<Vec<u8>>) -> TestImage {
    TestImage {
        layers,
        config: serde_json::json!({"Cmd": ["/bin/app"]}),
    }
}

/// The big files that both releases have.
fn libraries() -> Vec<TarEntry> {
    vec![
        TarEntry::Dir {
            path: "lib".into(),
            mode: 0o755,
            uid: 0,
            gid: 0,
        },
        TarEntry::file("lib/one", &noise(1, 300_000)),
        TarEntry::file("lib/two", &noise(2, 200_000)),
    ]
}

fn release_1() -> TestImage {
    image(vec![layer(&libraries())])
}

/// Release 2, one layer: the libraries of release 1 with new files around them.
fn release_2() -> TestImage {
    let mut entries = vec![TarEntry::file("etc/first", b"a small new file")];
    entries.extend(libraries());
    entries.extend([
        TarEntry::file("bin/app", &noise(3, 250_000)),
        // The same contents again, with the same owner and with another one.
        TarEntry::file("bin/app-copy", &noise(3, 250_000)),
        TarEntry::File {
            path: "bin/owned".into(),
            data: noise(1, 300_000),
            mode: 0o4755,
            uid: 101,
            gid: 102,
        },
        TarEntry::file("etc/empty", b""),
        TarEntry::Symlink {
            path: "bin/link".into(),
            target: "app".into(),
        },
        TarEntry::Hardlink {
            path: "bin/hard".into(),
            target: "bin/app".into(),
        },
        TarEntry::WithXattrs {
            path: "bin/ping".into(),
            data: b"with a capability".to_vec(),
            mode: 0o755,
            xattrs: vec![("security.capability".into(), vec![1, 0, 0, 2, 0, 32])],
        },
        TarEntry::Timed {
            path: "etc/timed".into(),
            data: vec![0; 300_000],
            mtime: 1_300_000_000,
        },
    ]);
    image(vec![layer(&entries)])
}

/// What a pull showed of a layer.
#[derive(Debug, PartialEq, Eq)]
enum Shown {
    /// The layer's size, and what a partial pull downloaded of it.
    Done(u64, Option<u64>),
    Failed(String),
}

struct Test {
    reg: FakeRegistry,
    dir: tempfile::TempDir,
}

impl Test {
    fn new() -> Test {
        Test {
            reg: FakeRegistry::start(false),
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn root(&self, store: &str) -> PathBuf {
        self.dir.path().join(store)
    }

    fn store(&self, name: &str, partial_pull: bool) -> Store {
        let mut store = Store::open_at(self.root(name), false, false).unwrap();
        store.use_partial_pull(partial_pull);
        store
    }

    fn pull(&self, store: &Store, tag: &str) -> Vec<Shown> {
        let mut shown = Vec::new();
        let name = format!("{}/app:{tag}", self.reg.host);
        store
            .pull(
                &name,
                &mut Registry::new(),
                u64::MAX,
                &HashMap::new,
                &mut |p| match p {
                    Progress::LayerDone {
                        bytes,
                        partial_bytes,
                        ..
                    } => shown.push(Shown::Done(bytes, partial_bytes)),
                    Progress::PartialFailed { why, .. } => shown.push(Shown::Failed(why.into())),
                    _ => {}
                },
            )
            .unwrap();
        let report = store.verify(false, &HashMap::new).unwrap();
        assert!(report.damaged.is_empty(), "{report:?}");
        shown
    }

    /// The layers in `store` are the ones that a full pull of `tag` stores.
    fn assert_like_a_full_pull(&self, store: &str, tag: &str) {
        let full = self.store("full", false);
        self.pull(&full, tag);
        let indexes = |store: &str| layer_indexes(&self.root(store));
        let stored = indexes(store);
        let wanted = indexes("full");
        assert!(!wanted.is_empty());
        for (name, index) in wanted {
            assert_eq!(stored.get(&name), Some(&index), "layer {name}");
        }
    }
}

fn layer_indexes(root: &Path) -> HashMap<String, String> {
    std::fs::read_dir(root.join("layers"))
        .unwrap()
        .map(|e| e.unwrap())
        .map(|e| {
            let name = e.file_name().into_string().unwrap();
            (name, std::fs::read_to_string(e.path()).unwrap())
        })
        .collect()
}

#[test]
fn only_the_missing_files_are_downloaded() {
    let t = Test::new();
    t.reg.push("app", "1", &release_1());
    let blobs = t.reg.push_chunked("app", "2", &release_2(), |_| {});
    let store = t.store("partial", true);
    t.pull(&store, "1");
    let shown = t.pull(&store, "2");

    let size = t.reg.blob(&blobs[0]).unwrap().len() as u64;
    let sent = t.reg.ranges_sent();
    let bytes: usize = sent.iter().map(|(_, _, length)| length).sum();
    assert_eq!(shown, [Shown::Done(size, Some(bytes as u64))]);
    // bin/app once, and bin/owned; not the libraries or the copy.
    assert!((550_000..600_000).contains(&bytes), "{sent:?}");
    // The lists, etc/first, bin/app, and bin/owned with the small files behind it.
    assert_eq!(sent.len(), 4, "{sent:?}");
    t.assert_like_a_full_pull("partial", "2");
}

#[test]
fn compressed_objects_are_used_too() {
    let t = Test::new();
    t.reg.push("app", "1", &release_1());
    t.reg.push_chunked("app", "2", &release_2(), |_| {});
    let store = t.store("partial", true);
    t.pull(&store, "1");
    let report = store
        .freeze_images(
            &FreezeSelect::Evictable,
            &HashMap::new,
            "",
            FreezeBudget::UNLIMITED,
        )
        .unwrap();
    assert_eq!(report.objects, 2, "{report:?}");
    let shown = t.pull(&store, "2");
    assert!(matches!(shown[..], [Shown::Done(_, Some(_))]), "{shown:?}");
    t.assert_like_a_full_pull("partial", "2");
}

#[test]
fn a_full_pull_is_used_when_it_is_better_or_nothing_else_works() {
    let t = Test::new();
    let whole = |shown: Vec<Shown>| {
        assert!(matches!(shown[..], [Shown::Done(_, None)]), "{shown:?}");
    };
    t.reg.push("app", "1", &release_1());
    t.reg.push_chunked("app", "2", &release_2(), |_| {});
    t.reg.push_chunked(
        "app",
        "small",
        &image(vec![layer(&[TarEntry::file("a", b"b")])]),
        |_| {},
    );
    t.reg.push_chunked("app", "no-split", &release_2(), |list| {
        list.as_object_mut().unwrap().remove("tarSplitDigest");
    });

    // Off, which is the default.
    let off = Store::open_at(t.root("off"), false, false).unwrap();
    t.pull(&off, "1");
    whole(t.pull(&off, "2"));
    // Gzip layers, and a small layer.
    let on = t.store("on", true);
    whole(t.pull(&on, "1"));
    whole(t.pull(&on, "small"));
    assert_eq!(t.reg.ranges_sent(), []);
    // No digest for the tar-split.
    whole(t.pull(&on, "no-split"));
    // Nothing is stored yet.
    t.reg.push_chunked("app", "1-chunked", &release_1(), |_| {});
    whole(t.pull(&t.store("empty", true), "1-chunked"));
}

#[test]
fn a_registry_that_ignores_ranges_is_asked_once() {
    let t = Test::new();
    t.reg.push("app", "1", &release_1());
    let mut two = release_2();
    two.layers.push(layer(&[
        TarEntry::file("lib/three", &noise(1, 300_000)),
        TarEntry::file("lib/four", &noise(4, 100_000)),
    ]));
    let blobs = t.reg.push_chunked("app", "2", &two, |_| {});
    t.reg.answer_ranges(Ranges::Ignored);
    let store = t.store("partial", true);
    t.pull(&store, "1");
    let shown = t.pull(&store, "2");
    let [
        Shown::Failed(why),
        Shown::Done(_, None),
        Shown::Done(_, None),
    ] = &shown[..]
    else {
        panic!("{shown:?}");
    };
    assert!(why.contains("HTTP 200"), "{why}");
    let gets = |digest: &String| {
        let request = format!("GET /v2/app/blobs/{digest}");
        t.reg.requests().iter().filter(|r| **r == request).count()
    };
    assert_eq!((gets(&blobs[0]), gets(&blobs[1])), (2, 1));
    t.assert_like_a_full_pull("partial", "2");
}

/// The names of the stored files.
fn objects(root: &Path) -> BTreeSet<PathBuf> {
    let mut names = BTreeSet::new();
    let mut dirs = vec![root.join("objects")];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
            } else {
                names.insert(path.strip_prefix(root).unwrap().to_path_buf());
            }
        }
    }
    names
}

/// Pull release 2 after release 1. Its partial pull must fail because of `why`; the full
/// pull after it must store the right layer, and nothing of the partial pull may be left.
fn assert_falls_back(t: &Test, store: &Store, why: &str) {
    let shown = t.pull(store, "2");
    let [Shown::Failed(said), Shown::Done(_, None)] = &shown[..] else {
        panic!("{shown:?}");
    };
    assert!(said.contains(why), "{said}");
    t.assert_like_a_full_pull("partial", "2");
    t.pull(&t.store("full", false), "1");
    assert_eq!(objects(&t.root("partial")), objects(&t.root("full")));
}

#[test]
fn a_changed_download_is_not_used() {
    let t = Test::new();
    t.reg.push("app", "1", &release_1());
    t.reg.push_chunked("app", "2", &release_2(), |_| {});
    t.reg.answer_ranges(Ranges::Corrupt);
    let store = t.store("partial", true);
    t.pull(&store, "1");
    assert_falls_back(&t, &store, "does not match its sha256");
}

/// The list is what its digest says, but it names a stored file for `lib/two` that the
/// layer does not have there: only the diff_id tells.
#[test]
fn a_file_list_that_lies_is_not_used() {
    let t = Test::new();
    let other = noise(9, 200_000);
    let mut one = release_1();
    one.layers.push(layer(&[TarEntry::file("other", &other)]));
    t.reg.push("app", "1", &one);
    t.reg.push_chunked("app", "2", &release_2(), |list| {
        for entry in list["entries"].as_array_mut().unwrap() {
            if entry["name"] == "lib/two" && entry["type"] == "reg" {
                entry["digest"] = sha256(&other).into();
            }
        }
    });
    let store = t.store("partial", true);
    t.pull(&store, "1");
    assert_falls_back(&t, &store, "sha256 mismatch");
}

/// The list gives a downloaded file another sha256 than it has.
#[test]
fn a_downloaded_file_must_match_its_sha256() {
    let t = Test::new();
    t.reg.push("app", "1", &release_1());
    t.reg.push_chunked("app", "2", &release_2(), |list| {
        for entry in list["entries"].as_array_mut().unwrap() {
            if entry["name"] == "bin/app" && entry["type"] == "reg" {
                entry["digest"] = sha256(b"something else").into();
            }
        }
    });
    let store = t.store("partial", true);
    t.pull(&store, "1");
    assert_falls_back(&t, &store, "does not match its sha256");
}
