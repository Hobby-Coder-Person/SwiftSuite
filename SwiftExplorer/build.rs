fn main() {
    println!("cargo:rerun-if-changed=app.manifest");
    println!("cargo:rerun-if-changed=assets/icon.ico");
    let dir = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let res = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("app.res");
    std::fs::write(&res, resources(&std::fs::read(dir.join("assets/icon.ico")).unwrap())).unwrap();
    println!("cargo:rustc-link-arg-bin=swiftexplorer={}", res.display());
    let m = dir.join("app.manifest");
    println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
    println!("cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}", m.display());
}

/// The icon and version details as a compiled resource file, which the linker
/// takes as it is, so that no resource compiler is needed.
fn resources(ico: &[u8]) -> Vec<u8> {
    let mut out = vec![];
    entry(&mut out, 0, 0, &[]); // the marker every such file starts with
    let n = u16::from_le_bytes([ico[4], ico[5]]) as usize;
    let mut group = ico[..6].to_vec();
    for i in 0..n {
        let e = &ico[6 + i * 16..][..16];
        let at = |o: usize| u32::from_le_bytes(e[o..o + 4].try_into().unwrap()) as usize;
        entry(&mut out, 3, i as u16 + 1, &ico[at(12)..at(12) + at(8)]);
        group.extend_from_slice(&e[..12]);
        group.extend_from_slice(&(i as u16 + 1).to_le_bytes());
    }
    entry(&mut out, 14, 1, &group);
    entry(&mut out, 16, 1, &version());
    out
}
fn entry(out: &mut Vec<u8>, kind: u16, id: u16, data: &[u8]) {
    out.extend((data.len() as u32).to_le_bytes());
    out.extend(32u32.to_le_bytes());
    for v in [0xffff, kind, 0xffff, id] {
        out.extend(v.to_le_bytes());
    }
    out.extend([0; 4]);
    out.extend((if kind == 0 { 0u16 } else { 0x1030 }).to_le_bytes());
    out.extend((if kind == 0 { 0u16 } else { 0x409 }).to_le_bytes());
    out.extend([0; 8]);
    out.extend(data);
    pad(out);
}
fn pad(v: &mut Vec<u8>) {
    v.resize(v.len().next_multiple_of(4), 0);
}
fn version() -> Vec<u8> {
    let v = std::env::var("CARGO_PKG_VERSION").unwrap();
    let n: Vec<u32> = v.split('.').map(|x| x.parse().unwrap_or(0)).collect();
    let mut fixed = vec![];
    for x in [
        0xfeef04bd,
        0x10000,
        n[0] << 16 | n[1],
        n[2] << 16,
        n[0] << 16 | n[1],
        n[2] << 16,
        0x3f,
        0,
        0x40004,
        1,
        0,
        0,
        0u32,
    ] {
        fixed.extend(x.to_le_bytes());
    }
    let text = [
        ("FileDescription", "SwiftExplorer"),
        ("ProductName", "SwiftExplorer"),
        ("InternalName", "swiftexplorer"),
        ("OriginalFilename", "swiftexplorer.exe"),
        ("FileVersion", &v),
        ("ProductVersion", &v),
    ];
    let strings: Vec<Vec<u8>> = text
        .iter()
        .map(|(k, v)| {
            let w: Vec<u16> = v.encode_utf16().chain([0]).collect();
            block(k, w.len() as u16, 1, &w.iter().flat_map(|c| c.to_le_bytes()).collect::<Vec<_>>(), &[])
        })
        .collect();
    let table = block("040904b0", 0, 1, &[], &strings);
    let var = block("Translation", 4, 0, &[0x09, 0x04, 0xb0, 0x04], &[]);
    block(
        "VS_VERSION_INFO",
        fixed.len() as u16,
        0,
        &fixed,
        &[block("StringFileInfo", 0, 1, &[], &[table]), block("VarFileInfo", 0, 1, &[], &[var])],
    )
}
fn block(key: &str, len: u16, text: u16, value: &[u8], kids: &[Vec<u8>]) -> Vec<u8> {
    let mut b = vec![0, 0];
    b.extend(len.to_le_bytes());
    b.extend(text.to_le_bytes());
    b.extend(key.encode_utf16().chain([0]).flat_map(u16::to_le_bytes));
    pad(&mut b);
    b.extend(value);
    for k in kids {
        pad(&mut b);
        b.extend(k);
    }
    let n = b.len() as u16;
    b[..2].copy_from_slice(&n.to_le_bytes());
    b
}
