use zcraft::protocol::{PacketReader, PacketWriter};

// Test clients receive absolute positions from ZCraft.
pub fn acknowledge(body: &[u8]) -> Vec<u8> {
    let mut r = PacketReader::new(body);
    let mut w = PacketWriter::new();
    w.write_varint(r.read_varint().unwrap());
    w.write_vec3(r.read_vec3().unwrap());
    let _velocity = r.read_vec3().unwrap();
    w.write_f32(r.read_f32().unwrap());
    w.write_f32(r.read_f32().unwrap());
    assert_eq!(r.read_i32().unwrap(), 0);
    w.into_bytes().to_vec()
}
