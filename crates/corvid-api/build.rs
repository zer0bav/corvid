// The web UI (`web/dist`) is embedded into the binary. When it has not been built yet,
// create a placeholder so the crate still compiles; run `npm run build` in `web/`.
fn main() {
    let dist = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../web/dist");
    if !dist.join("index.html").exists() {
        std::fs::create_dir_all(&dist).expect("create web/dist");
        std::fs::write(
            dist.join("index.html"),
            "<!doctype html><meta charset=utf-8><title>Corvid</title>\
             <p>The web UI has not been built. Run <code>npm install && npm run build</code> in <code>web/</code>.</p>",
        )
        .expect("write placeholder");
    }
    println!("cargo:rerun-if-changed=../../web/dist");
}
