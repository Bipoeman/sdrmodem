//! Reed-Solomon codec over GF(2^8), errors only.
//!
//! Port of Phil Karn's (KA9Q) `encode_rs_char`/`decode_rs_char` as used by Dire Wolf
//! (FX.25: fcr = 1, IL2P: fcr = 0; both gfpoly 0x11d, prim 1). Codewords are full length
//! (255 symbols); callers handle shortening.

// Index loops mirror the reference (Karn / Dire Wolf) code for easy comparison.
#![allow(clippy::needless_range_loop)]

const NN: usize = 255;
const A0: usize = NN; // log(0)

#[derive(Clone, Debug)]
pub struct ReedSolomon {
    alpha_to: [u8; 256],
    index_of: [usize; 256],
    /// Generator polynomial in index form.
    genpoly: Vec<usize>,
    nroots: usize,
    fcr: usize,
    prim: usize,
    iprim: usize,
}

#[inline]
fn modnn(mut x: usize) -> usize {
    while x >= NN {
        x -= NN;
        x = (x >> 8) + (x & NN);
    }
    x
}

impl ReedSolomon {
    pub fn new(gfpoly: u32, fcr: usize, prim: usize, nroots: usize) -> Self {
        assert!(prim > 0 && prim < 256 && fcr < 256 && nroots < 255);
        let mut alpha_to = [0u8; 256];
        let mut index_of = [0usize; 256];
        index_of[0] = A0;
        alpha_to[A0] = 0;
        let mut sr: u32 = 1;
        for i in 0..NN {
            index_of[sr as usize] = i;
            alpha_to[i] = sr as u8;
            sr <<= 1;
            if sr & 0x100 != 0 {
                sr ^= gfpoly;
            }
            sr &= 0xFF;
        }
        assert_eq!(sr, 1, "field generator polynomial is not primitive");

        let mut iprim = 1;
        while iprim % prim != 0 {
            iprim += NN;
        }
        let iprim = iprim / prim;

        // Generator polynomial (polynomial form), then convert to index form.
        let mut g = vec![0u8; nroots + 1];
        g[0] = 1;
        let mut root = fcr * prim;
        for i in 0..nroots {
            g[i + 1] = 1;
            for j in (1..=i).rev() {
                g[j] = if g[j] != 0 {
                    g[j - 1] ^ alpha_to[modnn(index_of[g[j] as usize] + root)]
                } else {
                    g[j - 1]
                };
            }
            g[0] = alpha_to[modnn(index_of[g[0] as usize] + root)];
            root += prim;
        }
        let genpoly = g.iter().map(|&v| index_of[v as usize]).collect();
        Self {
            alpha_to,
            index_of,
            genpoly,
            nroots,
            fcr,
            prim,
            iprim,
        }
    }

    pub fn nroots(&self) -> usize {
        self.nroots
    }

    /// Compute parity for `data` (length 255 - nroots).
    pub fn encode(&self, data: &[u8]) -> Vec<u8> {
        assert_eq!(data.len(), NN - self.nroots);
        let n = self.nroots;
        let mut bb = vec![0u8; n];
        for &d in data {
            let feedback = self.index_of[(d ^ bb[0]) as usize];
            if feedback != A0 {
                for j in 1..n {
                    bb[j] ^= self.alpha_to[modnn(feedback + self.genpoly[n - j])];
                }
            }
            bb.copy_within(1.., 0);
            bb[n - 1] = if feedback != A0 {
                self.alpha_to[modnn(feedback + self.genpoly[0])]
            } else {
                0
            };
        }
        bb
    }

    /// Correct a 255-symbol codeword in place. Returns the corrected positions, or `None` if
    /// uncorrectable.
    pub fn decode(&self, data: &mut [u8]) -> Option<Vec<usize>> {
        assert_eq!(data.len(), NN);
        let nr = self.nroots;
        let (a, idx) = (&self.alpha_to, &self.index_of);

        // Syndromes.
        let mut s = vec![data[0] as usize; nr];
        for &d in &data[1..] {
            for (i, si) in s.iter_mut().enumerate() {
                *si = if *si == 0 {
                    d as usize
                } else {
                    (d ^ a[modnn(idx[*si] + (self.fcr + i) * self.prim)]) as usize
                };
            }
        }
        let syn_error = s.iter().any(|&v| v != 0);
        if !syn_error {
            return Some(Vec::new());
        }
        let s: Vec<usize> = s.iter().map(|&v| idx[v]).collect();

        // Berlekamp-Massey.
        let mut lambda = vec![0u8; nr + 1];
        lambda[0] = 1;
        let mut b: Vec<usize> = lambda.iter().map(|&v| idx[v as usize]).collect();
        let mut t = vec![0u8; nr + 1];
        let mut el = 0usize;
        for r in 1..=nr {
            let mut discr = 0u8;
            for i in 0..r {
                if lambda[i] != 0 && s[r - i - 1] != A0 {
                    discr ^= a[modnn(idx[lambda[i] as usize] + s[r - i - 1])];
                }
            }
            let discr = idx[discr as usize];
            if discr == A0 {
                b.copy_within(0..nr, 1);
                b[0] = A0;
            } else {
                t[0] = lambda[0];
                for i in 0..nr {
                    t[i + 1] = if b[i] != A0 {
                        lambda[i + 1] ^ a[modnn(discr + b[i])]
                    } else {
                        lambda[i + 1]
                    };
                }
                if 2 * el < r {
                    el = r - el;
                    for i in 0..=nr {
                        b[i] = if lambda[i] == 0 {
                            A0
                        } else {
                            modnn(idx[lambda[i] as usize] + NN - discr)
                        };
                    }
                } else {
                    b.copy_within(0..nr, 1);
                    b[0] = A0;
                }
                lambda.copy_from_slice(&t);
            }
        }

        // Index form, degree.
        let lam: Vec<usize> = lambda.iter().map(|&v| idx[v as usize]).collect();
        let deg_lambda = lam.iter().rposition(|&v| v != A0).unwrap_or(0);

        // Chien search.
        let mut reg = lam.clone();
        let mut root = Vec::new();
        let mut loc = Vec::new();
        let mut k = self.iprim - 1;
        for i in 1..=NN {
            let mut q = 1u8;
            for j in (1..=deg_lambda).rev() {
                if reg[j] != A0 {
                    reg[j] = modnn(reg[j] + j);
                    q ^= a[reg[j]];
                }
            }
            if q == 0 {
                root.push(i);
                loc.push(k);
                if root.len() == deg_lambda {
                    break;
                }
            }
            k = modnn(k + self.iprim);
        }
        if root.len() != deg_lambda {
            return None;
        }

        // Omega = S * Lambda mod x^nr.
        let mut omega = vec![A0; nr + 1];
        let mut deg_omega = 0;
        for i in 0..nr {
            let mut tmp = 0u8;
            for j in (0..=deg_lambda.min(i)).rev() {
                if s[i - j] != A0 && lam[j] != A0 {
                    tmp ^= a[modnn(s[i - j] + lam[j])];
                }
            }
            if tmp != 0 {
                deg_omega = i;
            }
            omega[i] = idx[tmp as usize];
        }

        // Forney.
        for j in (0..root.len()).rev() {
            let mut num1 = 0u8;
            for i in (0..=deg_omega).rev() {
                if omega[i] != A0 {
                    num1 ^= a[modnn(omega[i] + i * root[j])];
                }
            }
            let num2 = a[modnn(root[j] * (self.fcr + NN - 1) + NN)];
            let mut den = 0u8;
            let mut i = deg_lambda.min(nr - 1) & !1;
            loop {
                if lam[i + 1] != A0 {
                    den ^= a[modnn(lam[i + 1] + i * root[j])];
                }
                if i < 2 {
                    break;
                }
                i -= 2;
            }
            if den == 0 {
                return None;
            }
            if num1 != 0 {
                data[loc[j]] ^=
                    a[modnn(idx[num1 as usize] + idx[num2 as usize] + NN - idx[den as usize])];
            }
        }
        Some(loc)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lcg(seed: &mut u32) -> u32 {
        *seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        *seed >> 8
    }

    fn check(fcr: usize, nroots: usize) {
        let rs = ReedSolomon::new(0x11d, fcr, 1, nroots);
        let mut seed = 42;
        for trial in 0..50 {
            let data: Vec<u8> = (0..255 - nroots).map(|_| lcg(&mut seed) as u8).collect();
            let parity = rs.encode(&data);
            let mut cw = data.clone();
            cw.extend(&parity);
            let clean = cw.clone();
            assert_eq!(rs.decode(&mut cw.clone()), Some(vec![]));
            // Up to nroots/2 symbol errors at random positions.
            let nerr = trial % (nroots / 2 + 1);
            let mut positions = Vec::new();
            while positions.len() < nerr {
                let p = lcg(&mut seed) as usize % 255;
                if !positions.contains(&p) {
                    positions.push(p);
                }
            }
            for &p in &positions {
                cw[p] ^= (lcg(&mut seed) as u8) | 1;
            }
            let fixed = rs.decode(&mut cw).expect("correctable");
            assert_eq!(cw, clean, "fcr {fcr} nroots {nroots} trial {trial}");
            assert_eq!(fixed.len(), nerr);
        }
    }

    #[test]
    fn fx25_codes() {
        for n in [16, 32, 64] {
            check(1, n);
        }
    }

    #[test]
    fn il2p_codes() {
        for n in [2, 4, 6, 8, 16] {
            check(0, n);
        }
    }

    #[test]
    fn too_many_errors_detected_usually() {
        let rs = ReedSolomon::new(0x11d, 1, 1, 16);
        let data = vec![0x5Au8; 239];
        let mut cw = data.clone();
        cw.extend(rs.encode(&data));
        for p in 0..20 {
            cw[p * 7] ^= 0xFF;
        }
        let r = rs.decode(&mut cw);
        assert!(r.is_none() || cw[..239] != data[..]);
    }
}
