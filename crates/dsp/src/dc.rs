//! DC blocker: y[n] = x[n] - x[n-1] + a * y[n-1].

use crate::Sample;

#[derive(Clone, Debug)]
pub struct DcBlocker<T: Sample> {
    a: f32,
    x1: T,
    y1: T,
}

impl<T: Sample> DcBlocker<T> {
    /// `a` close to 1.0 (e.g. 0.999) gives a narrow notch at DC.
    pub fn new(a: f32) -> Self {
        Self {
            a,
            x1: T::default(),
            y1: T::default(),
        }
    }

    #[inline]
    pub fn process(&mut self, x: T) -> T {
        let y = x + self.x1 * -1.0 + self.y1 * self.a;
        self.x1 = x;
        self.y1 = y;
        y
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_dc() {
        let mut dc = DcBlocker::<f32>::new(0.995);
        let mut y = 1.0;
        for _ in 0..5000 {
            y = dc.process(1.0);
        }
        assert!(y.abs() < 1e-3);
    }
}
