use adesh_linker::{
    pe::PeWriter,
    section::{MergedSection, SectionKind, flags},
    target::Target,
};

#[test]
fn pe_preserves_virtual_size_and_last_initialized_byte() {
    let target = Target::from_triple("x86_64-pc-windows-msvc").unwrap();
    let mut data = MergedSection::new(
        ".data",
        SectionKind::Data,
        flags::READ | flags::WRITE | flags::ALLOC,
        8,
    );
    data.data = vec![0; 8192];
    data.data[512] = 17;
    data.size = 8192;
    let image = PeWriter::encode_executable(
        &target,
        target.image_base + 4096,
        &[data],
        &[],
        &[],
        None,
        None,
        &[],
        &[],
        false,
    )
    .unwrap();
    let header = image.windows(8).position(|s| s == b".data\0\0\0").unwrap();
    let field =
        |i: usize| u32::from_le_bytes(image[header + i..header + i + 4].try_into().unwrap());
    assert_eq!(field(8), 8192);
    assert_eq!(field(16), 1024);
    assert_eq!(image[field(20) as usize + 512], 17);
}
