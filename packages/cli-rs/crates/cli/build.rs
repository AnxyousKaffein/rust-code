fn main() {
    println!("cargo::rustc-check-cfg=cfg(script)");
    println!("cargo::rerun-if-changed=build.rs");
    #[cfg(feature = "native-stdio-preview")]
    event_filters();
    // `upgrade` downloads the release archive of the target it was built for.
    println!("cargo::rustc-env=OPENCODE_NATIVE_TARGET={}", std::env::var("TARGET").expect("Cargo sets TARGET"));
    if std::env::var_os("CARGO_FEATURE_SCRIPT").is_some() {
        println!("cargo::rustc-cfg=script");
    }
    // A deeply nested plugin tree can exceed the Windows main thread's default 1 MiB stack in a debug build.
    let stack = 8 << 20;
    match std::env::var("CARGO_CFG_TARGET_ENV").as_deref() {
        Ok("msvc") => println!("cargo:rustc-link-arg-bin=opencode-native=/STACK:{stack}"),
        Ok("gnu") if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") => {
            println!("cargo:rustc-link-arg-bin=opencode-native=-Wl,--stack,{stack}");
        }
        _ => {}
    }
}

#[cfg(feature = "native-stdio-preview")]
fn event_filters() {
    // The filters are a subset of the events the client can decode. Use the API's query schema,
    // not the response union (which also includes server.connected and space-only events).
    let path = "../../../protocol/openapi.json";
    println!("cargo::rerun-if-changed={path}");
    let openapi: serde_json::Value = serde_json::from_reader(std::fs::File::open(path).expect("protocol OpenAPI"))
        .expect("valid protocol OpenAPI JSON");
    let query = openapi["paths"]["/api/event"]["get"]["parameters"]
        .as_array()
        .and_then(|parameters| parameters.iter().find(|parameter| parameter["name"] == "types"))
        .expect("event subscription types query parameter");
    let literals = query["schema"]["anyOf"]
        .as_array()
        .and_then(|variants| variants.iter().find_map(|variant| variant["enum"].as_array()))
        .expect("event subscription filter literals");
    let tags = literals
        .iter()
        .map(|value| value.as_str().filter(|tag| tag.is_ascii()).expect("ASCII event names"))
        .collect::<Vec<_>>();
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR"));
    std::fs::write(out.join("event-filters.rs"), format!("const FILTER_TYPES: &[&str] = &{tags:?};\n"))
        .expect("write generated event filter literals");
}
