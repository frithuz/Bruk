fn main() {
    std::process::exit(factory_verify::run(std::env::args_os().skip(1)));
}
