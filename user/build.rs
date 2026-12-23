fn main() {
    println!("cargo::rustc-link-arg-bins=--script=user/user.ld");
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed=user.ld");
}
