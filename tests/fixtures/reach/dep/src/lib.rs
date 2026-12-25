pub fn generated() -> &'static str {
    include_str!(concat!(env!("OUT_DIR"), "/generated.txt"))
}
