fn main() {
    println!("cargo::rerun-if-changed=database/migrations");
    println!("cargo::rerun-if-changed=resources");
    println!("cargo::rerun-if-changed=public");
}
