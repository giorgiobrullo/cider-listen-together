//! Checks that HTTPS works on this system: the app has its own OpenSSL, but the
//! certificates come from the system.

fn main() {
    let response = reqwest::blocking::get("https://ntfy.sh/v1/health").unwrap();
    println!("{}", response.status());
    assert!(response.status().is_success());
}
