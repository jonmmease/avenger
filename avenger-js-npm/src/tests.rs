use super::*;

fn project(root: &Path) -> Project {
    Project {
        root: root.to_owned(),
        cache: Some(root.join("cache")),
        vendor: false,
        locked: false,
        offline: false,
    }
}
const A: &str = "https://cdn.jsdelivr.net/npm/@s/a@1.0.0/+esm";
const B: &str = "https://cdn.jsdelivr.net/npm/b@2.0.0/+esm";
const META: &str = "https://data.jsdelivr.com/v1/packages/npm/@s/a/resolved?specifier=%5E1.0.0";

pub(super) fn client(entries: &[(&str, &str)]) -> Client {
    let mut c = Client::default();
    c.fake = Some(
        entries
            .iter()
            .map(|(k, v)| (k.to_string(), v.as_bytes().to_vec()))
            .collect(),
    );
    c
}

#[tokio::test]
async fn verify_graph_before_publishing_and_repair_only_on_request() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let mut p = project(root);
    let roots = BTreeSet::from(["@s/a@^1.0.0".to_owned(), "b@2.0.0".to_owned()]);
    let c = client(&[
        (META, r#"{"type":"npm","name":"@s/a","version":"1.0.0"}"#),
        (A, "export * from '/npm/b@2.0.0/+esm';"),
        (B, "import '/npm/@s/a@1.0.0/+esm'; throw Error()"),
    ]);
    let failed: Result<()> = p
        .transaction(&roots, Action::Prepare, async |_| bail!("bad export"), &c)
        .await;
    assert!(failed.is_err());
    assert!(!root.join("avenger.lock").exists());
    assert_eq!(c.requests(), 3);
    let pins = p
        .transaction(&roots, Action::Prepare, async |g| Ok(g.pins.clone()), &c)
        .await
        .unwrap();
    assert_eq!(pins.modules.len(), 2);
    p.offline = true;
    p.prepare(&roots, Action::Vendor, async |_| Ok(()))
        .await
        .unwrap();
    let file = filename(&pins.modules["b@2.0.0"].integrity).unwrap();
    let path = root.join(VENDOR).join(&file);
    let contents = fs::read(&path).unwrap();
    p.vendor = true;
    let cache = p.cache.take();
    p.prepare(&roots, Action::Prepare, async |_| Ok(()))
        .await
        .unwrap();
    fs::write(&path, "corrupt").unwrap();
    p.cache = cache;
    assert!(
        p.prepare(&roots, Action::Prepare, async |_| Ok(()))
            .await
            .is_err()
    );
    p.prepare(&roots, Action::Vendor, async |_| Ok(()))
        .await
        .unwrap();
    assert_eq!(fs::read(&path).unwrap(), contents);
    let snap = Snapshot::open(root).unwrap();
    let mut forged = pins.clone();
    forged.modules.get_mut("b@2.0.0").unwrap().imports.clear();
    assert!(snap.commit(p.cache().unwrap(), &forged).unwrap());
    assert!(
        p.prepare(&roots, Action::Prepare, async |_| Ok(()))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn retries_and_refuses_changed_cache_misses() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let p = project(root);
    let roots = BTreeSet::from(["b@2.0.0".to_owned()]);
    let c = client(&[(B, "export const b=1")]);
    let lock = root.join("avenger.lock");
    p.transaction(
        &roots,
        Action::Prepare,
        async |_| {
            if !lock.exists() {
                fs::write(&lock, "version=0\n[other]\nx=1")?
            }
            Ok(())
        },
        &c,
    )
    .await
    .unwrap();
    assert_eq!(c.requests(), 2);
    let before = fs::read_to_string(&lock).unwrap();
    assert!(before.contains("[other]"));
    let mut p = p;
    p.cache = Some(root.join("fresh"));
    let changed = client(&[(B, "export const b=2")]);
    assert!(
        p.transaction(&roots, Action::Prepare, async |_| Ok(()), &changed)
            .await
            .is_err()
    );
    assert_eq!(before, fs::read_to_string(lock).unwrap());
}

#[tokio::test]
async fn validate_metadata_and_bound_requests() {
    for reply in [
        r#"{"type":"npm","name":"a","version":"1.0.0"}"#,
        r#"{"type":"npm","name":"@s/a","version":"2.0.0"}"#,
        r#"{"type":"npm","name":"@s/a","version":null}"#,
    ] {
        assert!(
            client(&[(META, reply)])
                .resolve("@s/a@^1.0.0")
                .await
                .is_err()
        );
    }
    let c = client(&[(B, "")]);
    for _ in 0..256 {
        c.module("b@2.0.0").await.unwrap();
    }
    assert!(c.module("b@2.0.0").await.is_err());
}

#[cfg(unix)]
#[test]
fn reject_redirected_vendor_directories_and_files() {
    use std::os::unix::fs::symlink;
    for component in [
        "vendor",
        "vendor/avenger",
        VENDOR,
        "vendor/avenger/jsdelivr/test.esm",
    ] {
        let root = tempfile::tempdir().unwrap();
        let target = tempfile::tempdir().unwrap();
        let link = root.path().join(component);
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        symlink(target.path(), link).unwrap();
        assert!(
            Dir::open(root.path(), VENDOR, true)
                .and_then(|d| d.put("test.esm", b"evil"))
                .is_err()
        );
        assert_eq!(fs::read_dir(target.path()).unwrap().count(), 0);
    }
}
#[tokio::test]
async fn rebuild_approval_is_exact_and_protects_shared_dependencies() {
    let tmp = tempfile::tempdir().unwrap();
    let p = project(tmp.path());
    let roots = BTreeSet::from(["@s/a@1.0.0".into(), "b@2.0.0".into()]);
    let original = client(&[(A, "import '/npm/b@2.0.0/+esm'"), (B, "export const v=1")]);
    let initial = p
        .transaction(
            &roots,
            Action::Prepare,
            async |g| Ok(g.pins.clone()),
            &original,
        )
        .await
        .unwrap();
    let changed = "export const v=2";
    let new = client(&[(A, "import '/npm/b@2.0.0/+esm'"), (B, changed)]);
    let approval = BTreeMap::from([("b@2.0.0".into(), digest(changed.as_bytes()))]);
    let refresh = |name, accept| {
        p.transaction(
            &roots,
            Action::Update { name, accept },
            async |g| Ok(g.pins.clone()),
            &new,
        )
    };
    let e = refresh(Some("b".into()), approval.clone())
        .await
        .unwrap_err();
    assert!(e.to_string().contains("@s/a@1.0.0"));
    let e = refresh(None, BTreeMap::new()).await.unwrap_err();
    assert!(e.to_string().contains("--accept-rebuild"));
    assert_eq!(Snapshot::open(tmp.path()).unwrap().npm(), &initial);
    let revised = refresh(None, approval.clone()).await.unwrap();
    assert_eq!(revised.modules["b@2.0.0"].integrity, approval["b@2.0.0"]);
    assert!(refresh(None, approval).await.is_err());
    let empty = BTreeSet::new();
    let clear = Action::Update {
        name: None,
        accept: Default::default(),
    };
    p.transaction(&empty, clear, async |_| Ok(()), &new)
        .await
        .unwrap();
    assert_eq!(Snapshot::open(tmp.path()).unwrap().npm(), &Npm::default());
}

#[tokio::test]
async fn merged_lock_limits_apply_before_commit() {
    let tmp = tempfile::tempdir().unwrap();
    let p = project(tmp.path());
    let mut pins = Npm::default();
    for i in 0..8 {
        let id = format!("p{i}@1.0.0");
        pins.specifiers.insert(id.clone(), id.clone());
        pins.modules.insert(
            id,
            avenger_lock::Module {
                size: avenger_lock::MAX_BODY,
                integrity: digest(b"body"),
                imports: vec![],
            },
        );
    }
    let snap = Snapshot::open(tmp.path()).unwrap();
    snap.commit(p.cache().unwrap(), &pins).unwrap();
    let c = client(&[(B, "export const v=2")]);
    let roots = BTreeSet::from(["b@2.0.0".into()]);
    for mode in [
        Action::Prepare,
        Action::Update {
            name: Some("b".into()),
            accept: Default::default(),
        },
    ] {
        let failure = p
            .transaction(&roots, mode, async |_| Ok(()), &c)
            .await
            .unwrap_err();
        assert!(failure.to_string().contains("64 MiB"), "{failure}");
        assert_eq!(Snapshot::open(tmp.path()).unwrap().npm(), &pins);
    }
}
