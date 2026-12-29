//! Print LoRa chirp symbols for a payload: `lora_syms <sf> <cr 1-4> <crc 0|1> <implicit 0|1> <ldro 0|1> <hex>`.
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
    let hex = a.get(5).cloned().unwrap_or_default();
    let data: Vec<u8> = (0..hex.len() / 2)
        .map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap())
        .collect();
    let s: Vec<String> = c.encode(&data).iter().map(|x| x.to_string()).collect();
    println!("{}", s.join(" "));
}
