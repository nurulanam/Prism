fn main() {
    // Locates rattlekit.json (this crate's parent dir) and watches ui/ +
    // capabilities/ for changes; generate_context! embeds them.
    rattlekit_build::build();
}
