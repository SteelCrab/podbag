//! Compiles dev/cri/api.proto and dev/criu/rpc.proto with protox (no protoc needed) and
//! writes src/cri/pb.rs and src/checkpoint/rpc.rs.
use std::{env, fs, path::PathBuf};

fn main() {
    let repo = PathBuf::from(env::args().nth(1).expect("usage: podbag-cri-gen REPO"));
    let cri = repo.join("dev/cri");
    let fds = protox::compile([cri.join("api.proto")], [&cri]).expect("compile api.proto");
    let out = tempdir("cri");
    prost_build::Config::new()
        .out_dir(&out)
        .compile_fds(fds)
        .expect("generate Rust code");
    let code = fs::read_to_string(out.join("runtime.v1.rs")).expect("read generated code");
    let header = "// Generated from dev/cri/api.proto (k8s.io/cri-api, runtime.v1) by dev/cri/gen.sh.\n\
                  // Do not edit by hand.\n#![allow(clippy::all, clippy::pedantic)]\n\n";
    fs::write(repo.join("src/cri/pb.rs"), format!("{header}{code}")).expect("write pb.rs");

    // CRIU's RPC messages: the proto has no package, so prost names the file `_.rs`.
    let criu = repo.join("dev/criu");
    let fds = protox::compile([criu.join("rpc.proto")], [&criu]).expect("compile rpc.proto");
    let out = tempdir("criu");
    prost_build::Config::new()
        .out_dir(&out)
        .compile_fds(fds)
        .expect("generate Rust code for CRIU");
    let code = fs::read_to_string(out.join("_.rs")).expect("read generated CRIU code");
    let header = "// Generated from dev/criu/rpc.proto (CRIU v4.2 images/rpc.proto) by dev/cri/gen.sh.\n\
                  // Do not edit by hand.\n#![allow(clippy::all, clippy::pedantic)]\n\n";
    fs::create_dir_all(repo.join("src/checkpoint")).expect("make src/checkpoint");
    fs::write(repo.join("src/checkpoint/rpc.rs"), format!("{header}{code}"))
        .expect("write rpc.rs");
}

fn tempdir(name: &str) -> PathBuf {
    let dir = env::temp_dir().join(format!("podbag-cri-gen-{}-{name}", std::process::id()));
    fs::create_dir_all(&dir).expect("temp dir");
    dir
}
