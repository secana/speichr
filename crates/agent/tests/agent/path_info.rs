use speichr_agent::nix::parse_path_info;

/// The output of `nix path-info --json --json-format 1 --recursive` of Nix 2.35.6 for a path
/// with a deriver and a reference to itself, and for a content addressed file.
const SAMPLE: &[u8] = include_bytes!("data/path-info-nix-2.35.json");

#[test]
fn the_output_of_nix_path_info_becomes_the_paths_of_the_missing_request() {
    let paths = parse_path_info(SAMPLE).expect("the sample parses");

    let summary: Vec<_> = paths
        .iter()
        .map(|info| {
            (
                info.store_path.basename(),
                info.nar_hash.to_string(),
                info.nar_size.get(),
                info.references.len(),
                info.deriver
                    .as_ref()
                    .map(speichr_protocol::StorePath::basename),
                info.ca.as_ref().map(ToString::to_string),
            )
        })
        .collect();

    assert_eq!(
        summary,
        vec![
            (
                "9wr3gaww7d6rg7dx43qaicpxagmv8x4l-hello-2.12.3".to_string(),
                "sha256:0922pcxyqgghh5gyx7rx5waqamv4jbakasynsadn9y6ci4pyp17k".to_string(),
                113_096,
                1,
                Some("p2gjgp920l1zhc04wr72qd3vrbzy89vk-hello-2.12.3.drv".to_string()),
                None,
            ),
            (
                "dcmqgs2d9vbja9rjc9pjpx75apswga4q-hello.txt".to_string(),
                "sha256:0nvfb6wyyv6cn4k24s92sp7zdfsskybqhv4nsb9zippc7g0gdqda".to_string(),
                128,
                0,
                None,
                Some(
                    "fixed:sha256:0g9kakp7kpnsfk4p0q7v3bxfmijbpj8kbzww8krnbk48f3i9jv9w".to_string()
                ),
            ),
            (
                "j79ib8jw7p73431fxkx7n9590h4kb0gx-libiconv-115.100.1".to_string(),
                "sha256:1f8iva3b8jxcl6h1zpwsxzzv7zq8jnizgsnniwnql2n4qmifdn0q".to_string(),
                45_830_800,
                1,
                Some("440gzi4dj1glrh57lwhprzzsqshqmx05-libiconv-115.100.1.drv".to_string()),
                None,
            ),
        ]
    );
}

#[test]
fn output_that_is_not_the_object_form_is_rejected_with_a_reason() {
    let error = parse_path_info(b"[]").expect_err("an array is not supported");

    assert!(
        error
            .to_string()
            .contains("cannot read the output of `nix path-info`"),
        "{error}"
    );
}
