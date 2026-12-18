use std::env;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=RINNEGAN_BUILD_REVISION");

    let target = env::var("TARGET").expect("Cargo provides the target triple");
    println!("cargo:rustc-env=RINNEGAN_EMBEDDED_TARGET={target}");

    // The builder may provide the source revision explicitly. No source checkout
    // or version-control executable is needed at runtime.
    let revision = env::var("RINNEGAN_BUILD_REVISION").unwrap_or_default();
    let revision = revision.trim();
    assert!(
        !revision.contains(['\n', '\r']),
        "Build revision must be a single line"
    );
    println!("cargo:rustc-env=RINNEGAN_EMBEDDED_REVISION={revision}");
}
