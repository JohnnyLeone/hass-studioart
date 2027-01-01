//! SBC polyphase synthesis. Prototype coefficients from Bluetooth SIG
//! A2DP 1.4.1 Appendix B.8, Tables 8.23 and 8.24 (first half and centre).

const HALF_4: [f64; 21] = [
    0.00000000e+0,
    5.36548976e-4,
    1.49188357e-3,
    2.73370904e-3,
    3.83720193e-3,
    3.89205149e-3,
    1.86581691e-3,
    -3.06012286e-3,
    1.09137620e-2,
    2.04385087e-2,
    2.88757392e-2,
    3.21939290e-2,
    2.58767811e-2,
    6.13245186e-3,
    -2.88217274e-2,
    -7.76463494e-2,
    1.35593274e-1,
    1.94987841e-1,
    2.46636662e-1,
    2.81828203e-1,
    2.94315332e-1,
];
const HALF_8: [f64; 41] = [
    0.00000000e+0,
    1.56575398e-4,
    3.43256425e-4,
    5.54620202e-4,
    8.23919506e-4,
    1.13992507e-3,
    1.47640169e-3,
    1.78371725e-3,
    2.01182542e-3,
    2.10371989e-3,
    1.99454554e-3,
    1.61656283e-3,
    9.02154502e-4,
    -1.78805361e-4,
    -1.64973098e-3,
    -3.49717454e-3,
    5.65949473e-3,
    8.02941163e-3,
    1.04584443e-2,
    1.27472335e-2,
    1.46525263e-2,
    1.59045603e-2,
    1.62208471e-2,
    1.53184106e-2,
    1.29371806e-2,
    8.85757540e-3,
    2.92408442e-3,
    -4.91578024e-3,
    -1.46404076e-2,
    -2.61098752e-2,
    -3.90751381e-2,
    -5.31873032e-2,
    6.79989431e-2,
    8.29847578e-2,
    9.75753918e-2,
    1.11196689e-1,
    1.23264548e-1,
    1.33264415e-1,
    1.40753505e-1,
    1.45389847e-1,
    1.46955068e-1,
];

pub(super) struct Synthesis {
    matrix: [[f32; 8]; 16],
    window: [f32; 80],
    history: [[[f32; 2]; 16]; 10],
    newest: usize,
}

impl Synthesis {
    pub fn new(bands: usize) -> Self {
        let half: &[f64] = if bands == 8 { &HALF_8 } else { &HALF_4 };
        let mut window = [0.0; 80];
        for (i, w) in window[..10 * bands].iter_mut().enumerate() {
            let mirror = i.min(10 * bands - i);
            let flip = i > mirror && i % (2 * bands) == 0;
            *w = (half[mirror] * bands as f64 * if flip { 1.0 } else { -1.0 }) as f32;
        }
        let mut matrix = [[0.0; 8]; 16];
        for (i, row) in matrix[..2 * bands].iter_mut().enumerate() {
            let angle = std::f64::consts::PI * (i + bands / 2) as f64 / bands as f64;
            for (k, c) in row[..bands].iter_mut().enumerate() {
                *c = ((k as f64 + 0.5) * angle).cos() as f32;
            }
        }
        Self {
            matrix,
            window,
            history: [[[0.0; 2]; 16]; 10],
            newest: 0,
        }
    }

    pub fn block(&mut self, input: &[[f32; 2]], pcm: &mut Vec<[f32; 2]>) {
        let bands = input.len();
        self.newest = (self.newest + 9) % 10;
        for (row, slot) in self.matrix[..2 * bands]
            .iter()
            .zip(&mut self.history[self.newest])
        {
            let mut pair = [0.0; 2];
            for (s, c) in input.iter().zip(row) {
                pair[0] += s[0] * c;
                pair[1] += s[1] * c;
            }
            *slot = pair;
        }
        // Alternate the first and second half of successive transforms.
        let mut output = [[0.0; 2]; 8];
        for age in 0..10 {
            let row = &self.history[(self.newest + age) % 10];
            let start = (age % 2) * bands;
            for i in 0..bands {
                let c = self.window[age * bands + i];
                output[i][0] += row[start + i][0] * c;
                output[i][1] += row[start + i][1] * c;
            }
        }
        pcm.extend_from_slice(&output[..bands]);
    }
}
