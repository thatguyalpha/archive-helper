fn main() {
    #[cfg(target_os = "windows")]
    {
        // unrar_sys uses advapi32 (Reg*, OpenProcessToken, CryptGenRandom) without linking it explicitly.
        println!("cargo:rustc-link-lib=advapi32");
    }
}
