//! Encryption of the learned history at rest.
//!
//! The key (64 random bytes: 32 for AES-256-CBC, 32 for HMAC-SHA256) lives in
//! the user's login keychain as a generic password. Snapshots are sealed as
//! `iv (16) | AES-256-CBC/PKCS7 ciphertext | HMAC-SHA256 tag (32)`, the tag
//! covering `len(aad) | aad | iv | ciphertext` (encrypt-then-MAC). CommonCrypto
//! and Security come with macOS: no extra crates.
//!
//! The keychain item trusts the binary that created it. With ad-hoc signing a
//! rebuilt Kajiki is a different binary, so macOS asks once after each update
//! whether Kajiki may use the key.

use std::ffi::c_void;
use std::io;

use ime_core::history::HistoryCipher;

const ACCOUNT: &str = "history";
const KEY_LEN: usize = 64;
const IV_LEN: usize = 16;
const TAG_LEN: usize = 32;
const BLOCK_LEN: usize = 16;

type CFTypeRef = *const c_void;
type CFIndex = isize;
type OSStatus = i32;

#[repr(C)]
struct Opaque {
    _private: [u8; 0],
}

const ERR_SEC_SUCCESS: OSStatus = 0;
const ERR_SEC_ITEM_NOT_FOUND: OSStatus = -25300;
const ERR_SEC_DUPLICATE_ITEM: OSStatus = -25299;
/// The stored item is not a key of the expected size (not an OSStatus).
const BAD_ITEM: OSStatus = -1;

const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFBooleanTrue: CFTypeRef;
    static kCFTypeDictionaryKeyCallBacks: Opaque;
    static kCFTypeDictionaryValueCallBacks: Opaque;
    fn CFDictionaryCreate(
        allocator: CFTypeRef,
        keys: *const CFTypeRef,
        values: *const CFTypeRef,
        count: CFIndex,
        key_callbacks: *const Opaque,
        value_callbacks: *const Opaque,
    ) -> CFTypeRef;
    fn CFDataCreate(allocator: CFTypeRef, bytes: *const u8, length: CFIndex) -> CFTypeRef;
    fn CFDataGetBytePtr(data: CFTypeRef) -> *const u8;
    fn CFDataGetLength(data: CFTypeRef) -> CFIndex;
    fn CFDataGetTypeID() -> usize;
    fn CFGetTypeID(cf: CFTypeRef) -> usize;
    fn CFStringCreateWithBytes(
        allocator: CFTypeRef,
        bytes: *const u8,
        length: CFIndex,
        encoding: u32,
        is_external: u8,
    ) -> CFTypeRef;
    fn CFRelease(cf: CFTypeRef);
}

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    static kSecClass: CFTypeRef;
    static kSecClassGenericPassword: CFTypeRef;
    static kSecAttrService: CFTypeRef;
    static kSecAttrAccount: CFTypeRef;
    static kSecAttrLabel: CFTypeRef;
    static kSecValueData: CFTypeRef;
    static kSecReturnData: CFTypeRef;
    static kSecMatchLimit: CFTypeRef;
    static kSecMatchLimitOne: CFTypeRef;
    fn SecItemCopyMatching(query: CFTypeRef, result: *mut CFTypeRef) -> OSStatus;
    fn SecItemAdd(attributes: CFTypeRef, result: *mut CFTypeRef) -> OSStatus;
    #[cfg(test)]
    fn SecItemDelete(query: CFTypeRef) -> OSStatus;
    fn SecRandomCopyBytes(rnd: CFTypeRef, count: usize, bytes: *mut u8) -> i32;
}

// CommonCrypto (in libSystem).
const KCC_ENCRYPT: u32 = 0;
const KCC_DECRYPT: u32 = 1;
const KCC_ALGORITHM_AES: u32 = 0;
const KCC_OPTION_PKCS7_PADDING: u32 = 1;
const KCC_HMAC_ALG_SHA256: u32 = 2;
const KCC_SUCCESS: i32 = 0;

unsafe extern "C" {
    fn CCCrypt(
        op: u32,
        alg: u32,
        options: u32,
        key: *const c_void,
        key_length: usize,
        iv: *const c_void,
        data_in: *const c_void,
        data_in_length: usize,
        data_out: *mut c_void,
        data_out_available: usize,
        data_out_moved: *mut usize,
    ) -> i32;
    fn CCHmac(
        alg: u32,
        key: *const c_void,
        key_length: usize,
        data: *const c_void,
        data_length: usize,
        mac_out: *mut c_void,
    );
}

/// An owned Core Foundation object, released on drop.
struct Cf(CFTypeRef);

impl Drop for Cf {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` came from a CF Create/Copy call (we own one reference).
            unsafe { CFRelease(self.0) };
        }
    }
}

fn cf_string(s: &str) -> Cf {
    // SAFETY: the bytes are valid UTF-8 of the given length; CF copies them.
    Cf(unsafe {
        CFStringCreateWithBytes(
            std::ptr::null(),
            s.as_ptr(),
            s.len() as CFIndex,
            K_CF_STRING_ENCODING_UTF8,
            0,
        )
    })
}

fn cf_data(bytes: &[u8]) -> Cf {
    // SAFETY: `bytes` is valid for its length; CF copies it.
    Cf(unsafe { CFDataCreate(std::ptr::null(), bytes.as_ptr(), bytes.len() as CFIndex) })
}

/// A CFDictionary of `pairs` (CF retains keys and values).
fn cf_dictionary(pairs: &[(CFTypeRef, CFTypeRef)]) -> Cf {
    let keys: Vec<CFTypeRef> = pairs.iter().map(|p| p.0).collect();
    let values: Vec<CFTypeRef> = pairs.iter().map(|p| p.1).collect();
    // SAFETY: both arrays hold `pairs.len()` valid CF objects; the standard
    // CFType callbacks retain them for the dictionary's lifetime.
    Cf(unsafe {
        CFDictionaryCreate(
            std::ptr::null(),
            keys.as_ptr(),
            values.as_ptr(),
            pairs.len() as CFIndex,
            &raw const kCFTypeDictionaryKeyCallBacks,
            &raw const kCFTypeDictionaryValueCallBacks,
        )
    })
}

/// The key bytes: one heap allocation, wiped when dropped. They are filled in
/// place and only ever borrowed, so no copy is left behind on a stack (the
/// copies macOS keeps inside the Security framework are out of reach).
struct KeyBytes(Box<[u8; KEY_LEN]>);

impl KeyBytes {
    fn zeroed() -> Self {
        Self(Box::new([0u8; KEY_LEN]))
    }
}

impl std::fmt::Debug for KeyBytes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("KeyBytes(..)")
    }
}

impl Drop for KeyBytes {
    fn drop(&mut self) {
        for byte in self.0.iter_mut() {
            // SAFETY: `byte` is a valid, aligned &mut u8.
            unsafe { std::ptr::write_volatile(byte, 0) };
        }
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    }
}

/// Reads the key. macOS may show its keychain dialog and wait for the user
/// (it does not honour a request not to), so never call this on the main thread.
fn copy_key(service: &str) -> Result<KeyBytes, OSStatus> {
    let service = cf_string(service);
    let account = cf_string(ACCOUNT);
    // SAFETY: the kSec*/kCF* constants are immutable CF objects exported by the
    // frameworks; reading them is always valid.
    let status_and_result = unsafe {
        let query = cf_dictionary(&[
            (kSecClass, kSecClassGenericPassword),
            (kSecAttrService, service.0),
            (kSecAttrAccount, account.0),
            (kSecReturnData, kCFBooleanTrue),
            (kSecMatchLimit, kSecMatchLimitOne),
        ]);
        let mut result: CFTypeRef = std::ptr::null();
        let status = SecItemCopyMatching(query.0, &mut result);
        (status, Cf(result))
    };
    let (status, result) = status_and_result;
    if status != ERR_SEC_SUCCESS {
        return Err(status);
    }
    // SAFETY: `result` is a live CF object owned by `result`; its bytes are
    // read only while it is alive.
    unsafe {
        if result.0.is_null() || CFGetTypeID(result.0) != CFDataGetTypeID() {
            return Err(BAD_ITEM);
        }
        let len = CFDataGetLength(result.0);
        if len != KEY_LEN as CFIndex {
            return Err(BAD_ITEM);
        }
        let mut key = KeyBytes::zeroed();
        std::ptr::copy_nonoverlapping(CFDataGetBytePtr(result.0), key.0.as_mut_ptr(), KEY_LEN);
        Ok(key)
    }
}

fn add_key(service: &str, key: &KeyBytes) -> OSStatus {
    let service = cf_string(service);
    let account = cf_string(ACCOUNT);
    // Shown in Keychain Access, e.g. "Kajiki learning history key".
    let label = cf_string(&format!(
        "{} learning history key",
        crate::variant::current().data_name
    ));
    let data = cf_data(&key.0[..]);
    // SAFETY: as in `copy_key`; every value is a live CF object.
    unsafe {
        let attributes = cf_dictionary(&[
            (kSecClass, kSecClassGenericPassword),
            (kSecAttrService, service.0),
            (kSecAttrAccount, account.0),
            (kSecAttrLabel, label.0),
            (kSecValueData, data.0),
        ]);
        SecItemAdd(attributes.0, std::ptr::null_mut())
    }
}

fn fill_random(bytes: &mut [u8]) -> io::Result<()> {
    // SAFETY: writes exactly `bytes.len()` bytes into `bytes`; NULL is
    // kSecRandomDefault.
    let status = unsafe { SecRandomCopyBytes(std::ptr::null(), bytes.len(), bytes.as_mut_ptr()) };
    if status != 0 {
        return Err(io::Error::other("no random bytes"));
    }
    Ok(())
}

fn random_bytes<const N: usize>() -> io::Result<[u8; N]> {
    let mut bytes = [0u8; N];
    fill_random(&mut bytes)?;
    Ok(bytes)
}

/// The history cipher, with its key from the keychain (created on first use).
///
/// May block while macOS asks the user (after each update of an ad-hoc signed
/// build): call it off the main thread. An error status means the key cannot
/// be used (refused, locked keychain, damaged item); the existing key is never
/// replaced then, so the history stays readable later.
pub fn keychain_cipher() -> Result<KeychainCipher, OSStatus> {
    let variant = crate::variant::current();
    // `<bundle id>.history-key`: the development build has its own key.
    let service = variant.history_key_service();
    if variant.is_everyday() {
        // The history was encrypted with ReMozc's key before the rename: when
        // Kajiki has no key yet, take that one over (same bytes, new item).
        // If ReMozc's key exists but cannot be read now (refused, locked), stop
        // here rather than make a new key that could not open the history.
        match copy_key(&service) {
            Err(ERR_SEC_ITEM_NOT_FOUND) => {
                match copy_key(crate::variant::LEGACY_HISTORY_KEY_SERVICE) {
                    Ok(key) => {
                        return match add_key(&service, &key) {
                            ERR_SEC_SUCCESS | ERR_SEC_DUPLICATE_ITEM => {
                                keychain_cipher_for(&service)
                            }
                            status => Err(status),
                        };
                    }
                    Err(ERR_SEC_ITEM_NOT_FOUND) => {}
                    Err(status) => return Err(status),
                }
            }
            Ok(key) => return Ok(KeychainCipher { key }),
            Err(status) => return Err(status),
        }
    }
    keychain_cipher_for(&service)
}

fn keychain_cipher_for(service: &str) -> Result<KeychainCipher, OSStatus> {
    match copy_key(service) {
        Ok(key) => Ok(KeychainCipher { key }),
        Err(ERR_SEC_ITEM_NOT_FOUND) => {
            let mut key = KeyBytes::zeroed();
            fill_random(&mut key.0[..]).map_err(|_| BAD_ITEM)?;
            match add_key(service, &key) {
                ERR_SEC_SUCCESS => Ok(KeychainCipher { key }),
                // Another process created it meanwhile: use that one.
                ERR_SEC_DUPLICATE_ITEM => copy_key(service).map(|key| KeychainCipher { key }),
                status => Err(status),
            }
        }
        Err(status) => Err(status),
    }
}

/// AES-256-CBC + HMAC-SHA256 with a 64-byte key.
pub struct KeychainCipher {
    key: KeyBytes,
}

impl std::fmt::Debug for KeychainCipher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("KeychainCipher(..)")
    }
}

impl KeychainCipher {
    #[cfg(test)]
    fn with_key(key: [u8; KEY_LEN]) -> Self {
        Self {
            key: KeyBytes(Box::new(key)),
        }
    }

    fn enc_key(&self) -> &[u8] {
        &self.key.0[..32]
    }

    fn mac_key(&self) -> &[u8] {
        &self.key.0[32..]
    }

    fn tag(&self, aad: &[u8], iv: &[u8], ciphertext: &[u8]) -> [u8; TAG_LEN] {
        let mut input = Vec::with_capacity(8 + aad.len() + iv.len() + ciphertext.len());
        input.extend_from_slice(&(aad.len() as u64).to_le_bytes());
        input.extend_from_slice(aad);
        input.extend_from_slice(iv);
        input.extend_from_slice(ciphertext);
        let mut tag = [0u8; TAG_LEN];
        let mac_key = self.mac_key();
        // SAFETY: all pointers are valid for the given lengths; the tag buffer
        // holds a SHA-256 digest (32 bytes).
        unsafe {
            CCHmac(
                KCC_HMAC_ALG_SHA256,
                mac_key.as_ptr().cast(),
                mac_key.len(),
                input.as_ptr().cast(),
                input.len(),
                tag.as_mut_ptr().cast(),
            );
        }
        tag
    }

    fn crypt(&self, op: u32, iv: &[u8], input: &[u8]) -> io::Result<Vec<u8>> {
        let mut out = vec![0u8; input.len() + BLOCK_LEN];
        let mut moved = 0usize;
        let key = self.enc_key();
        // SAFETY: key (32), iv (16), input and out are valid for the lengths
        // passed; CommonCrypto writes at most `out.len()` bytes.
        let status = unsafe {
            CCCrypt(
                op,
                KCC_ALGORITHM_AES,
                KCC_OPTION_PKCS7_PADDING,
                key.as_ptr().cast(),
                key.len(),
                iv.as_ptr().cast(),
                input.as_ptr().cast(),
                input.len(),
                out.as_mut_ptr().cast(),
                out.len(),
                &mut moved,
            )
        };
        if status != KCC_SUCCESS || moved > out.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "history cipher failed",
            ));
        }
        out.truncate(moved);
        Ok(out)
    }
}

/// Compares in time independent of where the inputs differ.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

impl HistoryCipher for KeychainCipher {
    fn seal(&self, aad: &[u8], plain: &[u8]) -> io::Result<Vec<u8>> {
        let iv = random_bytes::<IV_LEN>()?;
        let ciphertext = self.crypt(KCC_ENCRYPT, &iv, plain)?;
        let tag = self.tag(aad, &iv, &ciphertext);
        let mut sealed = Vec::with_capacity(IV_LEN + ciphertext.len() + TAG_LEN);
        sealed.extend_from_slice(&iv);
        sealed.extend_from_slice(&ciphertext);
        sealed.extend_from_slice(&tag);
        Ok(sealed)
    }

    fn open(&self, aad: &[u8], sealed: &[u8]) -> io::Result<Vec<u8>> {
        let invalid =
            || io::Error::new(io::ErrorKind::InvalidData, "history authentication failed");
        if sealed.len() < IV_LEN + BLOCK_LEN + TAG_LEN {
            return Err(invalid());
        }
        let (iv, rest) = sealed.split_at(IV_LEN);
        let (ciphertext, tag) = rest.split_at(rest.len() - TAG_LEN);
        if ciphertext.len() % BLOCK_LEN != 0
            || !constant_time_eq(&self.tag(aad, iv, ciphertext), tag)
        {
            return Err(invalid());
        }
        self.crypt(KCC_DECRYPT, iv, ciphertext)
            .map_err(|_| invalid())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cipher() -> KeychainCipher {
        let mut key = [0u8; KEY_LEN];
        for (i, b) in key.iter_mut().enumerate() {
            *b = i as u8 ^ 0xA5;
        }
        KeychainCipher::with_key(key)
    }

    #[test]
    fn seal_and_open_round_trip() {
        let c = cipher();
        for len in [0usize, 1, 15, 16, 17, 1000, 2_000_003] {
            let plain: Vec<u8> = (0..len).map(|i| (i * 7 + 3) as u8).collect();
            let sealed = c.seal(b"header", &plain).unwrap();
            assert_eq!(c.open(b"header", &sealed).unwrap(), plain, "len {len}");
            if len >= 16 {
                assert!(
                    !sealed.windows(16).any(|w| w == &plain[..16]),
                    "plaintext leaked"
                );
            }
        }
    }

    #[test]
    fn fresh_iv_every_time() {
        let c = cipher();
        assert_ne!(
            c.seal(b"", b"same text").unwrap(),
            c.seal(b"", b"same text").unwrap()
        );
    }

    #[test]
    fn tampering_is_detected() {
        let c = cipher();
        let sealed = c
            .seal(b"aad", b"the history body, long enough for two blocks")
            .unwrap();
        for at in [0, IV_LEN, sealed.len() / 2, sealed.len() - 1] {
            let mut bad = sealed.clone();
            bad[at] ^= 0x01;
            let err = c.open(b"aad", &bad).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        }
        assert!(c.open(b"AAD", &sealed).is_err(), "aad is authenticated");
        assert!(c.open(b"aad", &sealed[..sealed.len() - 1]).is_err());
        assert!(c.open(b"aad", &[]).is_err());
    }

    #[test]
    fn another_key_cannot_open() {
        let sealed = cipher().seal(b"", b"secret words").unwrap();
        let other = KeychainCipher::with_key([7u8; KEY_LEN]);
        assert!(other.open(b"", &sealed).is_err());
    }

    #[test]
    fn debug_does_not_print_the_key() {
        assert_eq!(format!("{:?}", cipher()), "KeychainCipher(..)");
    }

    fn delete_item(service: &str) -> OSStatus {
        let service = cf_string(service);
        let account = cf_string(ACCOUNT);
        // SAFETY: as in `copy_key`.
        unsafe {
            let query = cf_dictionary(&[
                (kSecClass, kSecClassGenericPassword),
                (kSecAttrService, service.0),
                (kSecAttrAccount, account.0),
            ]);
            SecItemDelete(query.0)
        }
    }

    /// Talks to the real login keychain under a test service name (never the
    /// input method's) and deletes the item afterwards. Run by hand:
    /// `cargo test -p ime-bridge -- --ignored keychain_round_trip`.
    #[test]
    #[ignore]
    fn keychain_round_trip() {
        const TEST_SERVICE: &str = "io.github.salmonshake.inputmethod.Kajiki.test-key";
        let _ = delete_item(TEST_SERVICE);
        let first = keychain_cipher_for(TEST_SERVICE);
        let second = keychain_cipher_for(TEST_SERVICE);
        let deleted = delete_item(TEST_SERVICE);
        let (first, second) = (first.expect("created key"), second.expect("same key"));
        assert_eq!(deleted, ERR_SEC_SUCCESS);
        let sealed = first.seal(b"x", b"payload").unwrap();
        assert_eq!(second.open(b"x", &sealed).unwrap(), b"payload");
        assert_eq!(copy_key(TEST_SERVICE).unwrap_err(), ERR_SEC_ITEM_NOT_FOUND);
    }
}
