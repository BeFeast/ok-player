//! The code on the player's screen.
use rand_core::{CryptoRng, OsRng, RngCore};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

/// No digits, on purpose: the field of a version 1 app takes nothing else, so
/// that app cannot hand a version 2 code in clear text to a device that poses
/// as the player. No vowels and no Y, so no words.
pub const CODE_ALPHABET: &[u8; 20] = b"BCDFGHJKLMNPQRSTVWXZ";
pub const CODE_LEN: usize = 6;

/// Six letters of [`CODE_ALPHABET`]. Wiped when dropped.
#[derive(Clone)]
pub struct PairingCode([u8; CODE_LEN]);

impl PairingCode {
    pub fn generate() -> Self {
        Self::generate_with(&mut OsRng)
    }

    fn generate_with(rng: &mut (impl CryptoRng + RngCore)) -> Self {
        const LETTERS: u8 = CODE_ALPHABET.len() as u8;
        let mut code = [0; CODE_LEN];
        for letter in &mut code {
            *letter = loop {
                let mut byte = [0];
                rng.fill_bytes(&mut byte);
                // Drop the uneven tail, so that every letter is equally likely.
                if byte[0] < u8::MAX - u8::MAX % LETTERS {
                    break CODE_ALPHABET[usize::from(byte[0] % LETTERS)];
                }
            };
        }
        Self(code)
    }

    /// What a person typed, brought to its form by [`normalize_code`]. `None`
    /// until all six letters are there.
    pub fn parse(typed: &str) -> Option<Self> {
        Self::parse_bytes(typed.as_bytes())
    }

    pub(crate) fn parse_bytes(typed: &[u8]) -> Option<Self> {
        let mut code = Self([0; CODE_LEN]);
        let mut letters = letters(typed);
        for slot in &mut code.0 {
            *slot = letters.next()?;
        }
        Some(code)
    }

    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.0).expect("the alphabet is ASCII")
    }

    pub(crate) fn as_bytes(&self) -> &[u8; CODE_LEN] {
        &self.0
    }
}

impl Drop for PairingCode {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl ZeroizeOnDrop for PairingCode {}

impl std::fmt::Debug for PairingCode {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("PairingCode(..)")
    }
}

/// What the field shows while a person types: letters of the alphabet in upper
/// case, at most six, everything else dropped.
pub fn normalize_code(typed: &str) -> Zeroizing<String> {
    normalize_bytes(typed.as_bytes())
}

pub(crate) fn normalize_bytes(typed: &[u8]) -> Zeroizing<String> {
    // Reserved in full: growing would leave a copy behind.
    let mut code = Zeroizing::new(String::with_capacity(CODE_LEN));
    code.extend(letters(typed).take(CODE_LEN).map(char::from));
    code
}

fn letters(typed: &[u8]) -> impl Iterator<Item = u8> {
    typed
        .iter()
        .map(u8::to_ascii_uppercase)
        .filter(|letter| CODE_ALPHABET.contains(letter))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// Every byte value in turn.
    struct Counting(u8);

    impl RngCore for Counting {
        fn next_u32(&mut self) -> u32 {
            unreachable!("codes are drawn by the byte")
        }
        fn next_u64(&mut self) -> u64 {
            unreachable!("codes are drawn by the byte")
        }
        fn fill_bytes(&mut self, bytes: &mut [u8]) {
            for byte in bytes {
                *byte = self.0;
                self.0 = self.0.wrapping_add(1);
            }
        }
        fn try_fill_bytes(&mut self, bytes: &mut [u8]) -> Result<(), rand_core::Error> {
            self.fill_bytes(bytes);
            Ok(())
        }
    }

    impl CryptoRng for Counting {}

    #[test]
    fn every_letter_is_equally_likely() {
        let mut rng = Counting(0);
        let mut seen: HashMap<u8, u32> = HashMap::new();
        // 240 of the 256 byte values are used: 40 codes, each letter 12 times.
        for _ in 0..40 {
            for letter in PairingCode::generate_with(&mut rng).0 {
                *seen.entry(letter).or_default() += 1;
            }
        }
        assert_eq!(rng.0, 240);
        assert_eq!(seen.len(), CODE_ALPHABET.len());
        assert!(seen.values().all(|count| *count == 12), "{seen:?}");
        // The 16 values left over are skipped, not folded onto some letters.
        assert_eq!(PairingCode::generate_with(&mut rng).as_str(), "BCDFGH");
        assert_eq!(rng.0, 6);
    }

    #[test]
    fn a_code_never_has_a_digit() {
        let codes: Vec<_> = (0..2000).map(|_| PairingCode::generate()).collect();
        for code in &codes {
            let text = code.as_str();
            assert_eq!(text.len(), CODE_LEN);
            assert!(text.bytes().all(|b| b.is_ascii_uppercase()), "{text}");
            assert!(!text.contains(['A', 'E', 'I', 'O', 'U', 'Y']), "{text}");
        }
        let different: std::collections::HashSet<_> =
            codes.iter().map(|code| code.as_str()).collect();
        assert!(different.len() > 1900);
    }

    #[test]
    fn a_dropped_code_leaves_nothing_in_its_memory() {
        let mut slot = std::mem::MaybeUninit::<PairingCode>::uninit();
        slot.write(PairingCode(*b"BCDFGH"));
        let memory = slot.as_ptr().cast::<[u8; CODE_LEN]>();
        assert_eq!(&unsafe { memory.read_volatile() }, b"BCDFGH");
        unsafe { slot.assume_init_drop() };
        assert_eq!(unsafe { memory.read_volatile() }, [0; CODE_LEN]);
    }
}
