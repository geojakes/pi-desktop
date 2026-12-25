//! Prints the licences of the syntax definitions that colour code, for
//! `scripts/licences.mjs`.

fn main() {
    println!("{}", two_face::acknowledgement::listing().to_md());
}
