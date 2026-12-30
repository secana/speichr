use speichr_protocol::{Compression, FileSize, NarInfo, NarSize, PublicKey, SecretKey, StorePath};

const CACHE_NIXOS_ORG: &str = "cache.nixos.org-1:6NCHdD59X431o0gWypbMrAURkbJ16ZPMQFGspcDShjY=";
const OWN_CACHE: &str = "cache.example.org-1:zB+u3QFWkFX5UgYMzhA/RBwkO76Emc9LsO6UDb7mU78=";

const SAMPLES: [&str; 7] = [
    "cache.nixos.org-refs-deriver",
    "cache.nixos.org-no-refs",
    "cache.nixos.org-ca-fixed-flat",
    "cache.nixos.org-ca-fixed-recursive-xz",
    "own-build-refs-deriver",
    "own-build-self-reference",
    "own-build-no-refs",
];

fn sample(name: &str) -> String {
    sample_file(&format!("{name}.narinfo"))
}

fn key(text: &str) -> PublicKey {
    text.parse().unwrap()
}

fn trusted() -> Vec<PublicKey> {
    vec![key(CACHE_NIXOS_ORG), key(OWN_CACHE)]
}

#[test]
fn every_sample_is_written_back_as_nix_writes_it() {
    for name in SAMPLES {
        let text = sample(name);
        let narinfo: NarInfo = text.parse().unwrap_or_else(|e| panic!("{name}: {e}"));
        // cache.nixos.org leaves out the References line of a path without
        // references; Nix writes it empty.
        let expected = if text.contains("References:") {
            text
        } else {
            text.replace("Deriver:", "References: \nDeriver:")
        };
        assert_eq!(narinfo.to_string(), expected, "{name}");
    }
}

#[test]
fn reads_the_fields_of_a_narinfo_with_references_deriver_and_signature() {
    let narinfo: NarInfo = sample("cache.nixos.org-refs-deriver").parse().unwrap();
    assert_eq!(
        narinfo.store_path.to_string(),
        "/nix/store/04jsqp9qa8lnkyaa89d3bqbg3gzxhk0g-gh-2.106.0"
    );
    assert_eq!(narinfo.compression, Compression::Zstd);
    assert_eq!(narinfo.file_size, Some(FileSize::new(11_716_331)));
    assert_eq!(narinfo.nar_size, NarSize::new(42_728_096).unwrap());
    assert_eq!(narinfo.references.len(), 5);
    assert_eq!(
        narinfo.deriver.as_ref().map(StorePath::basename).as_deref(),
        Some("g3rzq43kik0v2ab0myjll0napnw4qhy5-gh-2.106.0.drv")
    );
    assert_eq!(narinfo.signatures.len(), 1);
    assert_eq!(narinfo.ca, None);
}

#[test]
fn reads_content_addresses() {
    let flat: NarInfo = sample("cache.nixos.org-ca-fixed-flat").parse().unwrap();
    assert_eq!(
        flat.ca.unwrap().as_str(),
        "fixed:sha256:1crwgbb0wjph42ni4hqryjxlv4vlr0hyk81g76id9fpa56ysq00w"
    );
    let recursive: NarInfo = sample("cache.nixos.org-ca-fixed-recursive-xz")
        .parse()
        .unwrap();
    assert!(
        recursive
            .ca
            .unwrap()
            .as_str()
            .starts_with("fixed:r:sha256:")
    );
    assert_eq!(recursive.compression, Compression::Xz);
}

#[test]
fn applies_the_defaults_of_nix_and_ignores_unknown_fields() {
    let text = "StorePath: /nix/store/04jsqp9qa8lnkyaa89d3bqbg3gzxhk0g-gh\n\
                URL: nar/x.nar\n\
                NarHash: sha256:0mdqa9w1p6cmli6976v4wi0sw9r4p5prkj7lzfd1877wk11c9c73\n\
                NarSize: 5\n\
                Deriver: unknown-deriver\n\
                Extra: something new\n";
    let narinfo: NarInfo = text.parse().unwrap();
    assert_eq!(narinfo.compression, Compression::Bzip2);
    assert_eq!(narinfo.deriver, None);
    assert!(narinfo.references.is_empty());
}

#[test]
fn rejects_invalid_narinfos_and_says_what_is_wrong() {
    let valid = sample("own-build-no-refs");
    let cases = [
        (
            "missing NarHash",
            remove_line(&valid, "NarHash:"),
            "NarHash is missing",
        ),
        (
            "missing NarSize",
            remove_line(&valid, "NarSize:"),
            "NarSize is missing",
        ),
        ("missing URL", remove_line(&valid, "URL:"), "URL is missing"),
        (
            "missing StorePath",
            remove_line(&valid, "StorePath:"),
            "StorePath is missing",
        ),
        (
            "repeated field",
            format!("{valid}NarSize: 1\n"),
            "appears twice",
        ),
        (
            "bad size",
            set_line(&valid, "NarSize", "big"),
            "NarSize: big",
        ),
        (
            "empty NAR",
            set_line(&valid, "NarSize", "0"),
            "a NAR is never empty",
        ),
        (
            "unknown compression",
            set_line(&valid, "Compression", "gzip"),
            "Compression: gzip",
        ),
        (
            "bad reference",
            set_line(&valid, "References", "not-a-path"),
            "not-a-path",
        ),
        (
            "line without a colon",
            format!("{valid}garbage\n"),
            "\"garbage\"",
        ),
        (
            "bad CA",
            format!("{valid}CA: fixed:r:sha256:short\n"),
            "fixed:r:sha256:short",
        ),
    ];
    for (name, text, expected) in cases {
        let err = text.parse::<NarInfo>().unwrap_err().to_string();
        assert!(err.contains(expected), "{name}: {err}");
    }
}

fn set_line(text: &str, key: &str, value: &str) -> String {
    let lines: Vec<String> = text
        .lines()
        .map(|line| match line.strip_prefix(key) {
            Some(rest) if rest.starts_with(':') => format!("{key}: {value}"),
            _ => line.to_owned(),
        })
        .collect();
    lines.join("\n") + "\n"
}

fn remove_line(text: &str, prefix: &str) -> String {
    let lines: Vec<&str> = text
        .lines()
        .filter(|line| !line.starts_with(prefix))
        .collect();
    lines.join("\n") + "\n"
}

#[test]
fn the_signatures_of_the_samples_verify_with_their_public_keys() {
    for name in SAMPLES {
        let narinfo: NarInfo = sample(name).parse().unwrap();
        assert!(narinfo.verify(&trusted()), "{name}");
    }
}

#[test]
fn a_signature_does_not_verify_after_a_field_changes() {
    let original: NarInfo = sample("cache.nixos.org-refs-deriver").parse().unwrap();
    let mut changed_hash = original.clone();
    changed_hash.nar_hash = sample("own-build-no-refs")
        .parse::<NarInfo>()
        .unwrap()
        .nar_hash;
    let mut changed_size = original.clone();
    changed_size.nar_size = NarSize::new(changed_size.nar_size.get() + 1).unwrap();
    let mut changed_reference = original.clone();
    changed_reference.references.pop();
    let mut changed_path = original.clone();
    changed_path.store_path = "04jsqp9qa8lnkyaa89d3bqbg3gzxhk0g-other".parse().unwrap();

    for (name, narinfo) in [
        ("NarHash", changed_hash),
        ("NarSize", changed_size),
        ("a reference", changed_reference),
        ("StorePath", changed_path),
    ] {
        assert!(!narinfo.verify(&trusted()), "{name}");
    }
}

#[test]
fn a_signature_of_an_untrusted_key_name_is_not_accepted() {
    let narinfo: NarInfo = sample("own-build-refs-deriver").parse().unwrap();
    assert!(narinfo.verify(&[key(OWN_CACHE)]));
    assert!(!narinfo.verify(&[key(CACHE_NIXOS_ORG)]));
    assert!(!narinfo.verify(&[]));
    // The right key under another name does not count either.
    let renamed = OWN_CACHE.replace("cache.example.org-1", "other-1");
    assert!(!narinfo.verify(&[key(&renamed)]));
}

#[test]
fn a_narinfo_signed_with_the_test_key_verifies_with_its_public_key() {
    let secret = test_secret_key();
    let public = key(&sample_file("speichr-test-1.public"));

    let mut narinfo: NarInfo = sample("own-build-no-refs").parse().unwrap();
    narinfo.signatures.clear();
    assert!(!narinfo.verify(std::slice::from_ref(&public)));
    narinfo.sign(&secret);
    assert!(narinfo.verify(std::slice::from_ref(&public)));
    assert!(!narinfo.verify(&trusted()));

    let reparsed: NarInfo = narinfo.to_string().parse().unwrap();
    assert!(reparsed.verify(&[public]));
}

#[test]
fn the_secret_key_file_of_nix_parses_and_derives_the_public_key() {
    let secret = test_secret_key();
    assert_eq!(secret.name(), "speichr-test-1");
    assert_eq!(
        secret.public_key().to_string(),
        sample_file("speichr-test-1.public")
    );
    assert_eq!(
        *secret.to_nix_string(),
        sample_file("speichr-test-1.secret").trim()
    );
}

fn sample_file(name: &str) -> String {
    let path = format!("{}/tests/data/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

fn test_secret_key() -> SecretKey {
    sample_file("speichr-test-1.secret").parse().unwrap()
}

#[test]
fn references_are_written_and_signed_sorted_without_duplicates() {
    let mut narinfo: NarInfo = sample("cache.nixos.org-refs-deriver").parse().unwrap();
    let sorted = narinfo.clone();
    narinfo.references.reverse();
    let first = narinfo.references[0].clone();
    narinfo.references.push(first);
    assert_eq!(narinfo.to_string(), sorted.to_string());
    assert_eq!(narinfo.fingerprint(), sorted.fingerprint());
}

#[test]
fn signing_again_with_one_key_replaces_its_signature() {
    let secret = test_secret_key();
    let public = key(&sample_file("speichr-test-1.public"));
    let mut narinfo: NarInfo = sample("own-build-no-refs").parse().unwrap();
    narinfo.signatures.clear();
    narinfo.sign(&secret);
    narinfo.nar_size = NarSize::new(narinfo.nar_size.get() + 1).unwrap();
    narinfo.sign(&secret);
    assert_eq!(narinfo.signatures.len(), 1);
    assert!(narinfo.verify(&[public]));
}
