//! The example configuration shipped in the packages must pass the same check as any other.

#[test]
fn the_shipped_example_is_valid() {
    let text = include_str!("../../../configs/example.toml");
    if let Err(e) = olu_config::Config::from_toml(text) {
        panic!("configs/example.toml: {e}");
    }
}
