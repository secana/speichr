//! The JSON of the upload API, as a client writes and reads it.

use speichr_api::MissingRequest;

const MISSING_REQUEST: &str = r#"{
  "paths": [
    {
      "store_path": "/nix/store/04jsqp9qa8lnkyaa89d3bqbg3gzxhk0g-gh-2.106.0",
      "nar_hash": "sha256:0mdqa9w1p6cmli6976v4wi0sw9r4p5prkj7lzfd1877wk11c9c73",
      "nar_size": 4096,
      "references": [
        "/nix/store/04jsqp9qa8lnkyaa89d3bqbg3gzxhk0g-gh-2.106.0",
        "/nix/store/0c3kx3zb4kmnydwdjlsrw2kbgpwl8g2d-glibc-2.40"
      ],
      "deriver": "/nix/store/1b9p07z77phvv2hf6gm9f5hjvr5p5hy2-gh-2.106.0.drv",
      "ca": "fixed:r:sha256:0mdqa9w1p6cmli6976v4wi0sw9r4p5prkj7lzfd1877wk11c9c73"
    },
    {
      "store_path": "/nix/store/0c3kx3zb4kmnydwdjlsrw2kbgpwl8g2d-glibc-2.40",
      "nar_hash": "sha256:0mdqa9w1p6cmli6976v4wi0sw9r4p5prkj7lzfd1877wk11c9c73",
      "nar_size": 1
    }
  ]
}"#;

#[test]
fn the_missing_request_of_a_client_round_trips_and_leaves_out_what_is_unset() {
    let request: MissingRequest = serde_json::from_str(MISSING_REQUEST).unwrap();

    assert_eq!(request.paths.len(), 2);
    assert_eq!(request.paths[0].references.len(), 2);
    assert_eq!(request.paths[1].deriver, None);
    assert!(request.paths[1].references.is_empty());
    let mut expected: serde_json::Value = serde_json::from_str(MISSING_REQUEST).unwrap();
    expected["paths"][1]["references"] = serde_json::json!([]);
    assert_eq!(serde_json::to_value(&request).unwrap(), expected);
}

#[test]
fn a_hash_or_size_that_is_not_valid_is_rejected_with_the_value_named() {
    let cases = [
        (
            "NarHash",
            r#"{"paths":[{"store_path":"/nix/store/04jsqp9qa8lnkyaa89d3bqbg3gzxhk0g-gh","nar_hash":"md5:abc","nar_size":1}]}"#,
            "md5:abc",
        ),
        (
            "empty NAR",
            r#"{"paths":[{"store_path":"/nix/store/04jsqp9qa8lnkyaa89d3bqbg3gzxhk0g-gh","nar_hash":"sha256:0mdqa9w1p6cmli6976v4wi0sw9r4p5prkj7lzfd1877wk11c9c73","nar_size":0}]}"#,
            "never empty",
        ),
    ];

    for (name, json, named) in cases {
        let error = serde_json::from_str::<MissingRequest>(json).unwrap_err();
        assert!(error.to_string().contains(named), "{name}: {error}");
    }
}
