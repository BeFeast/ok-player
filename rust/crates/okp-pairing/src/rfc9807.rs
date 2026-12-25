//! The published vectors of RFC 9807, C.1.1 and C.1.2 (ristretto255, SHA-512),
//! against the suite this crate pairs with. C.1.2 names both identities, as a
//! pairing does.
use opaque_ke::keypair::PublicKey;
use opaque_ke::{
    ClientLogin, ClientLoginFinishParameters, ClientRegistration,
    ClientRegistrationFinishParameters, CredentialFinalization, CredentialRequest,
    CredentialResponse, Identifiers, RegistrationRequest, RegistrationResponse, Ristretto255,
    ServerLogin, ServerLoginParameters, ServerRegistration, ServerSetup,
};
use rand_core::{CryptoRng, RngCore};

use crate::exchange::Suite;
use crate::{KE1_LEN, KE2_LEN, KE3_LEN};

struct Vector {
    context: &'static str,
    client_identity: Option<&'static str>,
    server_identity: Option<&'static str>,
    oprf_seed: &'static str,
    credential_identifier: &'static str,
    password: &'static str,
    envelope_nonce: &'static str,
    masking_nonce: &'static str,
    server_private_key: &'static str,
    server_public_key: &'static str,
    server_nonce: &'static str,
    client_nonce: &'static str,
    client_keyshare_seed: &'static str,
    server_keyshare_seed: &'static str,
    blind_registration: &'static str,
    blind_login: &'static str,
    registration_request: &'static str,
    registration_response: &'static str,
    registration_upload: &'static str,
    ke1: &'static str,
    ke2: &'static str,
    ke3: &'static str,
    export_key: &'static str,
    session_key: &'static str,
}

/// Hands out the inputs of a vector in the order the library asks for them.
struct Scripted(Vec<u8>);

/// The library reduces 64 random bytes to a blind. A vector gives the blind
/// itself, which these zeros after its 32 bytes leave as it is.
const REST_OF_A_BLIND: &str = "0000000000000000000000000000000000000000000000000000000000000000";

impl Scripted {
    fn new(parts: &[&str]) -> Self {
        Self(parts.iter().flat_map(|part| bytes(part)).collect())
    }
}

impl RngCore for Scripted {
    fn next_u32(&mut self) -> u32 {
        unreachable!("the exchange draws whole byte strings")
    }
    fn next_u64(&mut self) -> u64 {
        unreachable!("the exchange draws whole byte strings")
    }
    fn fill_bytes(&mut self, target: &mut [u8]) {
        assert!(self.0.len() >= target.len(), "the vector has run out");
        let rest = self.0.split_off(target.len());
        target.copy_from_slice(&std::mem::replace(&mut self.0, rest));
    }
    fn try_fill_bytes(&mut self, target: &mut [u8]) -> Result<(), rand_core::Error> {
        self.fill_bytes(target);
        Ok(())
    }
}

impl CryptoRng for Scripted {}

fn bytes(hex: &str) -> Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
        .collect()
}

#[test]
fn the_suite_gives_the_published_messages_and_keys() {
    for vector in VECTORS {
        let context = bytes(vector.context);
        let client = vector.client_identity.map(bytes);
        let server = vector.server_identity.map(bytes);
        let identifiers = Identifiers {
            client: client.as_deref(),
            server: server.as_deref(),
        };
        let parameters = || ServerLoginParameters {
            context: Some(&context),
            identifiers,
        };
        let password = bytes(vector.password);
        let credential = bytes(vector.credential_identifier);
        // The last part is the key of a dummy record, which no vector covers.
        let setup = ServerSetup::<Suite>::deserialize(
            &[
                bytes(vector.oprf_seed),
                bytes(vector.server_private_key),
                bytes(vector.server_public_key),
            ]
            .concat(),
        )
        .unwrap();
        let public: &PublicKey<Ristretto255> = setup.keypair().public();
        assert_eq!(public.serialize()[..], bytes(vector.server_public_key)[..]);

        let registration = ClientRegistration::<Suite>::start(
            &mut Scripted::new(&[vector.blind_registration, REST_OF_A_BLIND]),
            &password,
        )
        .unwrap();
        let request = registration.message.serialize();
        assert_eq!(request[..], bytes(vector.registration_request)[..]);
        let answer = ServerRegistration::start(
            &setup,
            RegistrationRequest::deserialize(&request).unwrap(),
            &credential,
        )
        .unwrap()
        .message
        .serialize();
        assert_eq!(answer[..], bytes(vector.registration_response)[..]);
        let registered = registration
            .state
            .finish(
                &mut Scripted::new(&[vector.envelope_nonce]),
                &password,
                RegistrationResponse::deserialize(&answer).unwrap(),
                ClientRegistrationFinishParameters::new(identifiers, None),
            )
            .unwrap();
        assert_eq!(registered.export_key[..], bytes(vector.export_key)[..]);
        assert_eq!(
            registered.message.serialize()[..],
            bytes(vector.registration_upload)[..]
        );
        let record = ServerRegistration::<Suite>::finish(registered.message);

        let login = ClientLogin::<Suite>::start(
            &mut Scripted::new(&[
                vector.blind_login,
                REST_OF_A_BLIND,
                vector.client_keyshare_seed,
                vector.client_nonce,
            ]),
            &password,
        )
        .unwrap();
        let ke1 = login.message.serialize();
        assert_eq!(ke1.len(), KE1_LEN);
        assert_eq!(ke1[..], bytes(vector.ke1)[..]);

        // The library also prepares a dummy record, and drops it.
        let dummy_masking_key = "11".repeat(64);
        let started = ServerLogin::start(
            &mut Scripted::new(&[
                &dummy_masking_key,
                vector.masking_nonce,
                vector.server_keyshare_seed,
                vector.server_nonce,
            ]),
            &setup,
            Some(record),
            CredentialRequest::deserialize(&ke1).unwrap(),
            &credential,
            parameters(),
        )
        .unwrap();
        let ke2 = started.message.serialize();
        assert_eq!(ke2.len(), KE2_LEN);
        assert_eq!(ke2[..], bytes(vector.ke2)[..]);

        let finished = login
            .state
            .finish(
                &mut Scripted::new(&[]),
                &password,
                CredentialResponse::deserialize(&ke2).unwrap(),
                ClientLoginFinishParameters::new(Some(&context), identifiers, None),
            )
            .unwrap();
        let ke3 = finished.message.serialize();
        assert_eq!(ke3.len(), KE3_LEN);
        assert_eq!(ke3[..], bytes(vector.ke3)[..]);
        assert_eq!(finished.session_key[..], bytes(vector.session_key)[..]);
        assert_eq!(finished.export_key[..], bytes(vector.export_key)[..]);

        let accepted = started
            .state
            .finish(
                CredentialFinalization::deserialize(&ke3).unwrap(),
                parameters(),
            )
            .unwrap();
        assert_eq!(accepted.session_key[..], bytes(vector.session_key)[..]);
    }
}

const VECTORS: [Vector; 2] = [
    Vector {
        context: "4f50415155452d504f43",
        client_identity: None,
        server_identity: None,
        oprf_seed: "\
            f433d0227b0b9dd54f7c4422b600e764e47fb503f1f9a0f0a47c6606b054a7fdc65347f1a08f277e\
            22358bbabe26f823fca82c7848e9a75661f4ec5d5c1989ef",
        credential_identifier: "31323334",
        password: "436f7272656374486f72736542617474657279537461706c65",
        envelope_nonce: "ac13171b2f17bc2c74997f0fce1e1f35bec6b91fe2e12dbd323d23ba7a38dfec",
        masking_nonce: "38fe59af0df2c79f57b8780278f5ae47355fe1f817119041951c80f612fdfc6d",
        server_private_key: "47451a85372f8b3537e249d7b54188091fb18edde78094b43e2ba42b5eb89f0d",
        server_public_key: "b2fe7af9f48cc502d016729d2fe25cdd433f2c4bc904660b2a382c9b79df1a78",
        server_nonce: "71cd9960ecef2fe0d0f7494986fa3d8b2bb01963537e60efb13981e138e3d4a1",
        client_nonce: "da7e07376d6d6f034cfa9bb537d11b8c6b4238c334333d1f0aebb380cae6a6cc",
        client_keyshare_seed: "82850a697b42a505f5b68fcdafce8c31f0af2b581f063cf1091933541936304b",
        server_keyshare_seed: "05a4f54206eef1ba2f615bc0aa285cb22f26d1153b5b40a1e85ff80da12f982f",
        blind_registration: "76cfbfe758db884bebb33582331ba9f159720ca8784a2a070a265d9c2d6abe01",
        blind_login: "6ecc102d2e7a7cf49617aad7bbe188556792d4acd60a1a8a8d2b65d4b0790308",
        registration_request: "5059ff249eb1551b7ce4991f3336205bde44a105a032e747d21bf382e75f7a71",
        registration_response: "\
            7408a268083e03abc7097fc05b587834539065e86fb0c7b6342fcf5e01e5b019b2fe7af9f48cc502\
            d016729d2fe25cdd433f2c4bc904660b2a382c9b79df1a78",
        registration_upload: "\
            76a845464c68a5d2f7e442436bb1424953b17d3e2e289ccbaccafb57ac5c36751ac5844383c77080\
            77dea41cbefe2fa15724f449e535dd7dd562e66f5ecfb95864eadddec9db5874959905117dad40a4\
            524111849799281fefe3c51fa82785c5ac13171b2f17bc2c74997f0fce1e1f35bec6b91fe2e12dbd\
            323d23ba7a38dfec634b0f5b96109c198a8027da51854c35bee90d1e1c781806d07d49b76de6a28b\
            8d9e9b6c93b9f8b64d16dddd9c5bfb5fea48ee8fd2f75012a8b308605cdd8ba5",
        ke1: "\
            c4dedb0ba6ed5d965d6f250fbe554cd45cba5dfcce3ce836e4aee778aa3cd44dda7e07376d6d6f03\
            4cfa9bb537d11b8c6b4238c334333d1f0aebb380cae6a6cc6e29bee50701498605b2c085d7b241ca\
            15ba5c32027dd21ba420b94ce60da326",
        ke2: "\
            7e308140890bcde30cbcea28b01ea1ecfbd077cff62c4def8efa075aabcbb47138fe59af0df2c79f\
            57b8780278f5ae47355fe1f817119041951c80f612fdfc6dd6ec60bcdb26dc455ddf3e718f102049\
            0c192d70dfc7e403981179d8073d1146a4f9aa1ced4e4cd984c657eb3b54ced3848326f70331953d\
            91b02535af44d9fedc80188ca46743c52786e0382f95ad85c08f6afcd1ccfbff95e2bdeb015b166c\
            6b20b92f832cc6df01e0b86a7efd92c1c804ff865781fa93f2f20b446c8371b671cd9960ecef2fe0\
            d0f7494986fa3d8b2bb01963537e60efb13981e138e3d4a1c4f62198a9d6fa9170c42c3c71f1971b\
            29eb1d5d0bd733e40816c91f7912cc4a660c48dae03e57aaa38f3d0cffcfc21852ebc8b405d15bd6\
            744945ba1a93438a162b6111699d98a16bb55b7bdddfe0fc5608b23da246e7bd73b47369169c5c90",
        ke3: "\
            4455df4f810ac31a6748835888564b536e6da5d9944dfea9e34defb9575fe5e2661ef61d2ae3929b\
            cf57e53d464113d364365eb7d1a57b629707ca48da18e442",
        export_key: "\
            1ef15b4fa99e8a852412450ab78713aad30d21fa6966c9b8c9fb3262a970dc62950d4dd4ed625982\
            29b1b72794fc0335199d9f7fcc6eaedde92cc04870e63f16",
        session_key: "\
            42afde6f5aca0cfa5c163763fbad55e73a41db6b41bc87b8e7b62214a8eedc6731fa3cb857d657ab\
            9b3764b89a84e91ebcb4785166fbb02cedfcbdfda215b96f",
    },
    Vector {
        context: "4f50415155452d504f43",
        client_identity: Some("616c696365"),
        server_identity: Some("626f62"),
        oprf_seed: "\
            f433d0227b0b9dd54f7c4422b600e764e47fb503f1f9a0f0a47c6606b054a7fdc65347f1a08f277e\
            22358bbabe26f823fca82c7848e9a75661f4ec5d5c1989ef",
        credential_identifier: "31323334",
        password: "436f7272656374486f72736542617474657279537461706c65",
        envelope_nonce: "ac13171b2f17bc2c74997f0fce1e1f35bec6b91fe2e12dbd323d23ba7a38dfec",
        masking_nonce: "38fe59af0df2c79f57b8780278f5ae47355fe1f817119041951c80f612fdfc6d",
        server_private_key: "47451a85372f8b3537e249d7b54188091fb18edde78094b43e2ba42b5eb89f0d",
        server_public_key: "b2fe7af9f48cc502d016729d2fe25cdd433f2c4bc904660b2a382c9b79df1a78",
        server_nonce: "71cd9960ecef2fe0d0f7494986fa3d8b2bb01963537e60efb13981e138e3d4a1",
        client_nonce: "da7e07376d6d6f034cfa9bb537d11b8c6b4238c334333d1f0aebb380cae6a6cc",
        client_keyshare_seed: "82850a697b42a505f5b68fcdafce8c31f0af2b581f063cf1091933541936304b",
        server_keyshare_seed: "05a4f54206eef1ba2f615bc0aa285cb22f26d1153b5b40a1e85ff80da12f982f",
        blind_registration: "76cfbfe758db884bebb33582331ba9f159720ca8784a2a070a265d9c2d6abe01",
        blind_login: "6ecc102d2e7a7cf49617aad7bbe188556792d4acd60a1a8a8d2b65d4b0790308",
        registration_request: "5059ff249eb1551b7ce4991f3336205bde44a105a032e747d21bf382e75f7a71",
        registration_response: "\
            7408a268083e03abc7097fc05b587834539065e86fb0c7b6342fcf5e01e5b019b2fe7af9f48cc502\
            d016729d2fe25cdd433f2c4bc904660b2a382c9b79df1a78",
        registration_upload: "\
            76a845464c68a5d2f7e442436bb1424953b17d3e2e289ccbaccafb57ac5c36751ac5844383c77080\
            77dea41cbefe2fa15724f449e535dd7dd562e66f5ecfb95864eadddec9db5874959905117dad40a4\
            524111849799281fefe3c51fa82785c5ac13171b2f17bc2c74997f0fce1e1f35bec6b91fe2e12dbd\
            323d23ba7a38dfec1ac902dc5589e9a5f0de56ad685ea8486210ef41449cd4d8712828913c5d2b68\
            0b2b3af4a26c765cff329bfb66d38ecf1d6cfa9e7a73c222c6efe0d9520f7d7c",
        ke1: "\
            c4dedb0ba6ed5d965d6f250fbe554cd45cba5dfcce3ce836e4aee778aa3cd44dda7e07376d6d6f03\
            4cfa9bb537d11b8c6b4238c334333d1f0aebb380cae6a6cc6e29bee50701498605b2c085d7b241ca\
            15ba5c32027dd21ba420b94ce60da326",
        ke2: "\
            7e308140890bcde30cbcea28b01ea1ecfbd077cff62c4def8efa075aabcbb47138fe59af0df2c79f\
            57b8780278f5ae47355fe1f817119041951c80f612fdfc6dd6ec60bcdb26dc455ddf3e718f102049\
            0c192d70dfc7e403981179d8073d1146a4f9aa1ced4e4cd984c657eb3b54ced3848326f70331953d\
            91b02535af44d9fea502150b67fe36795dd8914f164e49f81c7688a38928372134b7dccd50e09f8f\
            ed9518b7b2f94835b3c4fe4c8475e7513f20eb97ff0568a39caee3fd6251876f71cd9960ecef2fe0\
            d0f7494986fa3d8b2bb01963537e60efb13981e138e3d4a1c4f62198a9d6fa9170c42c3c71f1971b\
            29eb1d5d0bd733e40816c91f7912cc4a292371e7809a9031743e943fb3b56f51de903552fc91fba4\
            e7419029951c3970b2e2f0a9dea218d22e9e4e0000855bb6421aa3610d6fc0f4033a6517030d4341",
        ke3: "\
            7a026de1d6126905736c3f6d92463a08d209833eb793e46d0f7f15b3e0f62c7643763c02bbc6b8d3\
            d15b63250cae98171e9260f1ffa789750f534ac11a0176d5",
        export_key: "\
            1ef15b4fa99e8a852412450ab78713aad30d21fa6966c9b8c9fb3262a970dc62950d4dd4ed625982\
            29b1b72794fc0335199d9f7fcc6eaedde92cc04870e63f16",
        session_key: "\
            ae7951123ab5befc27e62e63f52cf472d6236cb386c968cc47b7e34f866aa4bc7638356a73cfce92\
            becf39d6a7d32a1861f12130e824241fe6cab34fbd471a57",
    },
];
