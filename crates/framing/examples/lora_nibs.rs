//! Decode LoRa symbols to nibbles: `lora_nibs <sf> <cr> <crc> <implicit> <ldro> <sym>...`.
fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let p = |i: usize| a[i].parse::<u8>().unwrap();
    let c = framing::lora::LoraCoding {
        sf: p(0),
        cr: p(1),
        crc: p(2) == 1,
        implicit: p(3) == 1,
        ldro: p(4) == 1,
    };
    let s: Vec<u16> = a[5..].iter().map(|x| x.parse().unwrap()).collect();
    let n = c.nibbles(&s);
    println!(
        "{}",
        n.iter()
            .map(|x| format!("{x:x}"))
            .collect::<Vec<_>>()
            .join(" ")
    );
}
