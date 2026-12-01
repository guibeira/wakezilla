#[path = "../build_support.rs"]
mod build_support;

#[test]
fn release_build_reuses_a_prebuilt_frontend_when_available() {
    assert!(!build_support::frontend_build_is_required(true, true, true));
    assert!(build_support::frontend_build_is_required(true, false, true));
    assert!(build_support::frontend_build_is_required(true, true, false));
}

#[test]
fn trunk_selects_the_wasm_bindgen_version_used_by_the_workspace() {
    fn bindgen_version(lock: &str) -> String {
        let lock: toml::Value = toml::from_str(lock).expect("valid Cargo.lock");
        lock["package"]
            .as_array()
            .unwrap()
            .iter()
            .find(|pkg| pkg["name"].as_str() == Some("wasm-bindgen"))
            .expect("wasm-bindgen package")["version"]
            .as_str()
            .unwrap()
            .to_owned()
    }
    assert_eq!(
        bindgen_version(include_str!("../frontend/Cargo.lock")),
        bindgen_version(include_str!("../Cargo.lock"))
    );
}
