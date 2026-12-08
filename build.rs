//! Rebuilds the crate when a migration is added, because the migrations are compiled in.

fn main() {
    println!("cargo::rerun-if-changed=database/migrations");
}
