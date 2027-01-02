use super::super::frame::{self, HubFrame, MachineFrame};
use super::super::keys::Identity;
use super::super::keys::Kind;
use super::super::socket::{Data, Outbox, Received};
use super::super::stream::Line;
use super::aws_lc_rs::cipher_suite::{TLS13_AES_128_GCM_SHA256, TLS13_CHACHA20_POLY1305_SHA256};
use super::aws_lc_rs::kx_group::{MLKEM768, SECP384R1MLKEM1024, X25519, X25519MLKEM768};
use super::*;
use std::cell::RefCell;
use std::rc::Rc;
use tokio::io::{DuplexStream, duplex, split};
use tokio::join;
use tokio_rustls::rustls::pki_types::PrivateKeyDer;
use tokio_rustls::rustls::{ClientConnection, HandshakeKind, RootCertStore};

fn device(id: &str) -> Device {
    Device::new(SigningKey::generate(), id, Kind::Machine)
}

fn devices() -> [Device; 3] {
    ["aaaaaaaaaaaa", "bbbbbbbbbbbb", "cccccccccccc"].map(device)
}

type Made = Result<TlsStream<DuplexStream>, Failed>;

impl Device {
    fn trusted(&self) -> Trusted {
        Trusted {
            machine_id: self.identity.machine_id.clone(),
            fingerprint: self.identity.fingerprint(),
        }
    }

    async fn connect(&self, stream: DuplexStream, required: &Self) -> Made {
        let trusted = required.trusted();
        let made = connect_over(stream, self, &trusted);
        made.await.map_err(Failed::of)
    }

    async fn accept(&self, stream: DuplexStream, required: &Self) -> Made {
        let trusted = required.trusted();
        let made = accept_over(stream, self, &trusted);
        made.await.map_err(Failed::of)
    }
}

fn run(what: impl Future<Output = ()>) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build();
    runtime.unwrap().block_on(what);
}

fn why(made: Made) -> Failed {
    made.map(drop).expect_err("there is no connection")
}

/// Does this to the bytes that a hub passes on, and returns once it returns `None`: the circuit is cut then.
async fn pass(
    from: impl AsyncRead + Unpin,
    to: impl AsyncWrite + Unpin,
    what: impl FnMut(Vec<u8>) -> Option<Vec<u8>>,
) {
    let (mut from, mut to, mut what) = (from, to, what);
    let mut room = vec![0; 1 << 14];
    while let Ok(read @ 1..) = from.read(&mut room).await {
        let Some(bytes) = what(room[..read].to_vec()) else {
            return;
        };
        if to.write_all(&bytes).await.is_err() {
            break;
        }
    }
    std::future::pending().await
}

#[test]
fn both_talk_at_once_and_each_hears_the_end_that_was_said() {
    run(async {
        let [a, b, _] = devices();
        let (one, two) = duplex(1 << 16);
        let (one, two) = join!(a.connect(one, &b), b.accept(two, &a));
        let (one, two) = (one.unwrap(), two.unwrap());
        let tls = one.get_ref().1;
        assert_eq!(
            tls.negotiated_cipher_suite().unwrap().suite().as_str(),
            Some("TLS13_AES_256_GCM_SHA384")
        );
        let speak = |stream, with: u8| async move {
            let (mut reader, mut writer) = split(stream);
            let write = async {
                writer.write_all(&vec![with; 1 << 20]).await.unwrap();
                writer.shutdown().await.unwrap();
            };
            let mut heard = Vec::new();
            let (_, read) = join!(write, reader.read_to_end(&mut heard));
            read.unwrap();
            heard
        };
        let (heard, other) = join!(speak(one, 1), speak(two, 2));
        assert!(heard == vec![2; 1 << 20] && other == vec![1; 1 << 20]);

        let (one, two) = duplex(1 << 16);
        let (one, two) = join!(a.connect(one, &b), b.accept(two, &a));
        let (mut one, mut two) = (one.unwrap(), two.unwrap());
        two.write_all(b"half of an ans").await.unwrap();
        two.flush().await.unwrap();
        drop(two);
        let mut heard = Vec::new();
        let ended = one.read_to_end(&mut heard).await.unwrap_err();
        assert_eq!(ended.kind(), io::ErrorKind::UnexpectedEof);
        assert_eq!(heard, b"half of an ans");
    });
}

#[test]
fn a_key_that_is_only_shown_proves_nothing() {
    run(async {
        let [a, b, thief] = devices();
        // It knows everything of the machine but its private key.
        let pretend = |other: &Device| {
            let shown = CertificateDer::from(other.key.verify_key().to_spki());
            let signer = Arc::new(Signer(thief.key.clone()));
            Arc::new(CertifiedKey::new(vec![shown], signer))
        };
        let meant = meant(&a.identity.fingerprint(), &b.identity.fingerprint());
        let bad = |failed| {
            let bad: Error = CertificateError::BadSignature.into();
            matches!(failed, Failed::Unproven(it) if it.to_string() == bad.to_string())
        };
        let (one, two) = duplex(1 << 16);
        let mut config = client(&a.key, &b.trusted(), meant.clone());
        config.client_auth_cert_resolver =
            Arc::new(AlwaysResolvesClientRawPublicKeys::new(pretend(&a)));
        let one = TlsConnector::from(Arc::new(config)).connect("b".try_into().unwrap(), one);
        let (_one, two) = join!(one, b.accept(two, &a));
        assert!(bad(why(two)));

        let (one, two) = duplex(1 << 16);
        let mut config = server(&b.key, &a.trusted(), meant);
        config.cert_resolver = Arc::new(AlwaysResolvesServerRawPublicKeys::new(pretend(&b)));
        let two = TlsAcceptor::from(Arc::new(config)).accept(two);
        let (one, _two) = join!(a.connect(one, &b), two);
        assert!(bad(why(one)));
    });
}

#[test]
fn neither_side_takes_another_key_and_both_learn_it() {
    run(async {
        let [a, b, c] = devices();
        // Another machine, or the same one with another key.
        for other in [c, device("aaaaaaaaaaaa")] {
            let (one, two) = duplex(1 << 16);
            let meant = meant(&a.identity.fingerprint(), &b.identity.fingerprint());
            // It says what `a` would say.
            let config = Arc::new(client(&other.key, &b.trusted(), meant));
            let one = TlsConnector::from(config).connect("a".try_into().unwrap(), one);
            let (one, two) = join!(one, b.accept(two, &a));
            assert!(matches!(why(two), Failed::Unproven(_)));
            // As TLS has it, this one believes that there is a connection.
            let problem = one.unwrap().read_u8().await.unwrap_err();
            assert!(matches!(Failed::of(problem), Failed::Unproven(_)));

            // So our own waits for the other side's word, and never says that there is one.
            let (one, two) = duplex(1 << 16);
            let posing = Device {
                key: other.key.clone(),
                identity: a.identity.clone(),
            };
            let b_trusted = b.trusted();
            let one = connect_over(one, &posing, &b_trusted);
            let (one, two) = join!(one, b.accept(two, &a));
            assert!(matches!(why(one.map_err(Failed::of)), Failed::Unproven(_)));
            assert!(matches!(why(two), Failed::Unproven(_)));

            let (one, two) = duplex(1 << 16);
            let meant = super::meant(&b.identity.fingerprint(), &a.identity.fingerprint());
            let config = Arc::new(server(&other.key, &b.trusted(), meant));
            let two = TlsAcceptor::from(config).accept(two);
            let (one, two) = join!(b.connect(one, &a), two);
            assert!(matches!(why(one), Failed::Unproven(_)));
            assert!(matches!(
                Failed::of(two.map(drop).unwrap_err()),
                Failed::Unproven(_)
            ));
        }
    });
}

#[test]
fn a_hub_that_mixes_circuits_up_gets_no_connection() {
    run(async {
        let [a, b, c] = devices();
        let disagree = |made| matches!(why(made), Failed::Unproven(_));
        // What `a` opened comes back to it, as if `b` had.
        let (one, two) = duplex(1 << 16);
        let (one, two) = join!(a.connect(one, &b), a.accept(two, &b));
        assert!(disagree(one) && disagree(two));
        // `a` opened it to `c`.
        let (one, two) = duplex(1 << 16);
        let (one, two) = join!(a.connect(one, &c), b.accept(two, &a));
        assert!(disagree(one) && disagree(two));
        // It comes from `a`, and the hub says from `c`.
        let (one, two) = duplex(1 << 16);
        let (one, two) = join!(a.connect(one, &b), b.accept(two, &c));
        assert!(disagree(one) && disagree(two));
        // Both have opened one, or both were told of one.
        let (one, two) = duplex(1 << 16);
        let (one, two) = join!(a.connect(one, &b), b.connect(two, &a));
        assert!(one.is_err() && two.is_err());
        let (one, two) = duplex(1 << 16);
        let one =
            tokio::time::timeout(LIMIT, async { join!(a.accept(one, &b), b.accept(two, &a)) });
        assert!(one.await.is_err(), "each waits for the other to begin");
        assert!(matches!(check_other(&a, &a.trusted()), Err(Failed::Itself)));
        let copy = Device {
            key: a.key.clone(),
            identity: Identity::sign(&a.key, "dddddddddddd", Kind::Sandbox),
        };
        assert!(matches!(
            check_other(&a, &copy.trusted()),
            Err(Failed::Itself)
        ));
    });
}

/// Of two circuits between the same two machines, which are alike in everything.
#[test]
fn a_hub_that_swaps_two_circuits_in_the_middle_breaks_both() {
    run(async {
        let [a, b, _] = devices();
        let mut ends = Vec::new();
        let is_swapped = Rc::new(std::cell::Cell::new(false));
        let mut passed = Vec::new();
        let queues: [Rc<RefCell<Vec<Vec<u8>>>>; 2] = Default::default();
        for at in 0..2 {
            let (one, near) = duplex(1 << 16);
            let (far, two) = duplex(1 << 16);
            let ((from_a, to_a), (from_b, to_b)) = (split(near), split(far));
            let (is_swapped, queues) = (is_swapped.clone(), queues.clone());
            passed.push(async move {
                let swap = |bytes: Vec<u8>| {
                    if !is_swapped.get() {
                        return Some(bytes);
                    }
                    queues[1 - at].borrow_mut().push(bytes);
                    Some(queues[at].borrow_mut().pop().unwrap_or_default())
                };
                join!(pass(from_a, to_b, swap), pass(from_b, to_a, Some));
            });
            ends.push((one, two));
        }
        let talk = async {
            let mut made = Vec::new();
            for (one, two) in ends {
                let (one, two) = join!(a.connect(one, &b), b.accept(two, &a));
                made.push((one.unwrap(), two.unwrap()));
            }
            is_swapped.set(true);
            for round in 0..2 {
                for (one, _) in &mut made {
                    one.write_all(&[round; 10]).await.unwrap();
                    one.flush().await.unwrap();
                    tokio::task::yield_now().await;
                }
            }
            let mut heard = 0;
            for (_, two) in &mut made {
                // One may be left with nothing at all, when both rounds came in one piece.
                heard += usize::from(matches!(timeout(LIMIT, two.read_u8()).await, Ok(Ok(_))));
            }
            assert_eq!(heard, 0);
        };
        let second = passed.pop().unwrap();
        tokio::select! {
            () = talk => {}
            _ = async { join!(passed.pop().unwrap(), second) } => panic!("a circuit was over"),
        }
    });
}

/// Whatever a hub does to the bytes, nobody reads what wasn't written, or takes a part for all of it.
#[test]
fn a_hub_can_only_break_a_connection() {
    const SAID: &[u8] = b"an answer with an end";
    #[derive(Clone, Copy)]
    enum Doing {
        Nothing,
        Flip,
        Cut,
        Twice,
        Leave,
    }
    async fn talk(a: &Device, b: &Device, doing: Doing, is_back: bool, at: usize) -> (bool, usize) {
        let (one, near) = duplex(1 << 16);
        let (far, two) = duplex(1 << 16);
        let ((from_a, to_a), (from_b, to_b)) = (split(near), split(far));
        let total = std::cell::Cell::new(0);
        let tamper = |mut bytes: Vec<u8>| {
            let begun = total.replace(total.get() + bytes.len());
            if !(begun..begun + bytes.len()).contains(&at) {
                return Some(bytes);
            }
            let at = at - begun;
            match doing {
                Doing::Nothing => {}
                Doing::Flip => bytes[at] ^= 0x10,
                Doing::Cut => return None,
                Doing::Twice => bytes.extend_from_within(at..),
                Doing::Leave => bytes.truncate(at),
            }
            Some(bytes)
        };
        let relay = async {
            // Both directions are over with one.
            if is_back {
                tokio::select! {
                    () = pass(from_b, to_a, tamper) => {}
                    () = pass(from_a, to_b, Some) => {}
                }
            } else {
                tokio::select! {
                    () = pass(from_a, to_b, tamper) => {}
                    () = pass(from_b, to_a, Some) => {}
                }
            }
            std::future::pending().await
        };
        let say = async |made: Made| {
            let mut stream = made.map_err(drop)?;
            let mut heard = Vec::new();
            let (mut reader, mut writer) = split(&mut stream);
            let write = async {
                writer.write_all(SAID).await?;
                writer.shutdown().await
            };
            let (_, read) = join!(write, reader.read_to_end(&mut heard));
            assert!(SAID.starts_with(&heard));
            let is_whole = read.is_ok();
            assert!(!is_whole || heard == SAID);
            is_whole.then_some(()).ok_or(())
        };
        let one = async { timeout(LIMIT, async { say(a.connect(one, b).await).await }).await };
        let two = async { timeout(LIMIT, async { say(b.accept(two, a).await).await }).await };
        let (one, two) = tokio::select! {
            ended = async { join!(one, two) } => ended,
            () = relay => unreachable!(),
        };
        let is_fine = |it| matches!(it, Ok(Ok(())));
        (is_fine(one) && is_fine(two), total.get())
    }
    run(async {
        let [a, b, _] = devices();
        for is_back in [false, true] {
            let (is_fine, total) = talk(&a, &b, Doing::Nothing, is_back, 0).await;
            assert!(is_fine && total > 7000, "{is_back}: {is_fine} {total}");
            let step = 397;
            let end = total - 80;
            for at in (0..end).step_by(step).chain((end..total).step_by(3)) {
                for doing in [Doing::Cut, Doing::Leave] {
                    let (is_fine, _) = talk(&a, &b, doing, is_back, at).await;
                    assert!(!is_fine, "at {at} of {total}");
                }
                // These may do nothing: what comes after the end isn't read, and some bits of a record's head
                // say nothing.
                for doing in [Doing::Flip, Doing::Twice] {
                    talk(&a, &b, doing, is_back, at).await;
                }
            }
        }
    });
}

/// How another program may differ from what is wanted here.
type Change<T> = (&'static str, fn(&mut T));

#[test]
fn whoever_offers_anything_else_is_refused() {
    fn with(change: impl Fn(&mut CryptoProvider)) -> Arc<CryptoProvider> {
        let mut provider = provider().as_ref().clone();
        change(&mut provider);
        Arc::new(provider)
    }
    let groups = [MLKEM768, SECP384R1MLKEM1024, X25519MLKEM768, X25519];
    let suites = [TLS13_AES_128_GCM_SHA256, TLS13_CHACHA20_POLY1305_SHA256];
    let providers = groups
        .map(|group| with(|it| it.kx_groups = vec![group]))
        .into_iter()
        .chain(suites.map(|suite| with(|it| it.cipher_suites = vec![suite])));
    let clients: [Change<ClientConfig>; 2] = [
        ("no protocol", |it| it.alpn_protocols.clear()),
        ("another version", |it| it.alpn_protocols[0][14] = b'2'),
    ];
    let servers: [Change<ServerConfig>; 2] = [
        ("no protocol", |it| it.alpn_protocols.clear()),
        ("another version", |it| it.alpn_protocols[0][14] = b'2'),
    ];
    run(async {
        let [a, b, _] = devices();
        let (a_id, b_id) = (a.identity.fingerprint(), b.identity.fingerprint());
        let as_client = async |config: ClientConfig| {
            let (one, two) = duplex(1 << 16);
            let one = TlsConnector::from(Arc::new(config)).connect("b".try_into().unwrap(), one);
            let one = async {
                let mut one = one.await?;
                one.write_all(b"a request").await?;
                one.read_u8().await
            };
            join!(one, b.accept(two, &a))
        };
        let as_server = async |config: ServerConfig| {
            let (one, two) = duplex(1 << 16);
            let two = TlsAcceptor::from(Arc::new(config)).accept(two);
            let two = async {
                let mut two = two.await?;
                two.write_u8(TAKEN).await?;
                two.flush().await?;
                two.read_u8().await
            };
            let one = async {
                let mut one = a.connect(one, &b).await?;
                one.write_u8(5).await.map_err(Failed::of)?;
                one.flush().await.map_err(Failed::of)?;
                Ok::<_, Failed>(one)
            };
            join!(one, two)
        };
        let good_client = || client(&a.key, &b.trusted(), meant(&a_id, &b_id));
        let good_server = || server(&b.key, &a.trusted(), meant(&a_id, &b_id));
        // Unchanged, they are taken.
        assert_eq!(as_client(good_client()).await.0.unwrap(), TAKEN);
        assert_eq!(as_server(good_server()).await.1.unwrap(), 5);

        for provider in providers {
            let what = format!("{:?} {:?}", provider.kx_groups, provider.cipher_suites);
            let required = Arc::new(Required(b.trusted()));
            let shown = AlwaysResolvesClientRawPublicKeys::new(certified(&a.key));
            let mut config = ClientConfig::builder_with_provider(provider.clone())
                .with_protocol_versions(&[&TLS13])
                .unwrap()
                .dangerous()
                .with_custom_certificate_verifier(required)
                .with_client_cert_resolver(Arc::new(shown));
            config.alpn_protocols = good_client().alpn_protocols;
            let (one, two) = as_client(config).await;
            assert!(one.is_err() && two.is_err(), "{what}");

            let required = Arc::new(Required(a.trusted()));
            let shown = AlwaysResolvesServerRawPublicKeys::new(certified(&b.key));
            let mut config = ServerConfig::builder_with_provider(provider)
                .with_protocol_versions(&[&TLS13])
                .unwrap()
                .with_client_cert_verifier(required)
                .with_cert_resolver(Arc::new(shown));
            config.alpn_protocols = good_server().alpn_protocols;
            let (one, two) = as_server(config).await;
            assert!(one.is_err() && two.is_err(), "{what}");
        }
        for (what, change) in clients {
            let mut config = good_client();
            change(&mut config);
            let (one, two) = as_client(config).await;
            assert!(
                one.is_err() && matches!(why(two), Failed::Unproven(_)),
                "{what}"
            );
        }
        for (what, change) in servers {
            let mut config = good_server();
            change(&mut config);
            let (one, two) = as_server(config).await;
            assert!(
                two.is_err() && matches!(why_not(one), Failed::Unproven(_)),
                "{what}"
            );
        }

        // The right protocol, and a key of another kind: Ed25519, ML-DSA-65, or none at all.
        let ed25519 = ::aws_lc_rs::signature::Ed25519KeyPair::generate().unwrap();
        let ml_dsa_65 = ::aws_lc_rs::signature::PqdsaKeyPair::generate(
            &::aws_lc_rs::signature::ML_DSA_65_SIGNING,
        );
        let ders = [
            ed25519.to_pkcs8v1().unwrap().as_ref().to_vec(),
            ml_dsa_65.unwrap().to_pkcs8v1().unwrap().as_ref().to_vec(),
        ];
        for der in ders {
            let der = PrivateKeyDer::Pkcs8(der.into());
            let key = aws_lc_rs::sign::any_supported_type(&der).unwrap();
            // It shows the key that is required, and can only sign with its own.
            let shown = CertificateDer::from(a.key.verify_key().to_spki());
            let shown = Arc::new(CertifiedKey::new(vec![shown], key.clone()));
            let mut config = good_client();
            config.client_auth_cert_resolver =
                Arc::new(AlwaysResolvesClientRawPublicKeys::new(shown));
            let (one, two) = as_client(config).await;
            assert!(one.is_err() && two.is_err());
            let shown = CertificateDer::from(b.key.verify_key().to_spki());
            let shown = Arc::new(CertifiedKey::new(vec![shown], key));
            let mut config = good_server();
            config.cert_resolver = Arc::new(AlwaysResolvesServerRawPublicKeys::new(shown));
            let (one, two) = as_server(config).await;
            assert!(one.is_err() && two.is_err());
        }

        // Certificates, as everyone else has them.
        let mut config = ClientConfig::builder_with_provider(provider())
            .with_protocol_versions(&[&TLS13])
            .unwrap()
            .with_root_certificates(RootCertStore::empty())
            .with_no_client_auth();
        config.alpn_protocols = good_client().alpn_protocols;
        let (one, two) = as_client(config).await;
        assert!(one.is_err() && two.is_err());
        let mut config = ServerConfig::builder_with_provider(provider())
            .with_protocol_versions(&[&TLS13])
            .unwrap()
            .with_no_client_auth()
            .with_cert_resolver(good_server().cert_resolver);
        config.alpn_protocols = good_server().alpn_protocols;
        // One that doesn't ask who this is can't have checked it.
        assert!(as_server(config).await.0.is_err());
    });
}

fn why_not<T>(made: Result<T, Failed>) -> Failed {
    made.map(drop).expect_err("there is no connection")
}

#[test]
fn an_older_version_of_tls_is_refused() {
    run(async {
        let [a, b, _] = devices();
        // The hello of TLS 1.2, with one cipher suite and ML-DSA-87 for signatures.
        let mut hello = vec![0x16, 3, 1, 0, 55, 1, 0, 0, 51, 3, 3];
        hello.extend([7; 32]);
        hello.extend([0, 0, 2, 0xc0, 0x30, 1, 0]);
        hello.extend([0, 8, 0, 13, 0, 4, 0, 2, 9, 6]);
        let (mut one, two) = duplex(1 << 16);
        one.write_all(&hello).await.unwrap();
        let Failed::Unproven(problem) = why(b.accept(two, &a).await) else {
            panic!("it is refused for that");
        };
        let problem = problem.to_string();
        assert!(problem.contains("SupportedVersions"), "{problem}");
    });
}

/// A hub between two machines in one program, which passes on what one says to the other until it lies. Both have only
/// this one circuit, with the number 1 for whoever opened it.
struct Hub {
    lines: [Line; 2],
}

impl Hub {
    fn new() -> Self {
        let lines = [(); 2].map(|()| Line::new(Rc::new(Outbox::default())));
        Self { lines }
    }

    fn translate(side: usize, Data(said): Data) -> Received<HubFrame> {
        let circuit = [2, 1][side];
        if said.is_binary() {
            let mut bytes = said.into_data().to_vec();
            bytes[..4].copy_from_slice(&u32::to_be_bytes(circuit));
            return Received::Data(bytes.into());
        }
        let from = "aaaaaaaaaaaa".to_owned();
        Received::Frame(match frame::decode(said.to_text().unwrap()).unwrap() {
            MachineFrame::CircuitOpen { .. } => HubFrame::CircuitOpen { circuit, from },
            MachineFrame::CircuitWindow { bytes, .. } => HubFrame::CircuitWindow { circuit, bytes },
            MachineFrame::CircuitClose { reason, .. } => HubFrame::CircuitClose { circuit, reason },
            _ => unreachable!(),
        })
    }

    async fn pass(&self) {
        loop {
            for (side, line) in self.lines.iter().enumerate() {
                while let Some(said) = line.next() {
                    let other = &self.lines[1 - side];
                    other.take(Self::translate(side, said)).unwrap();
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    async fn meet(&self, a: &Device, b: &Device) -> (Peer, Peer) {
        let (one, two) = (self.lines[0].circuits(), self.lines[1].circuits());
        let (a_trusted, b_trusted) = (a.trusted(), b.trusted());
        let accept = async { accept(two.accept().await.unwrap(), b, &a_trusted).await };
        let made = tokio::select! {
            made = async { join!(connect(&one, a, &b_trusted), accept) } => made,
            () = self.pass() => unreachable!(),
        };
        (made.0.unwrap(), made.1.unwrap())
    }

    /// To the one that opened it.
    fn end(&self, reason: CircuitEnd) {
        let end = HubFrame::CircuitClose { circuit: 1, reason };
        self.lines[0].take(Received::Frame(end)).unwrap();
    }
}

/// Else a half would be taken for the whole, and what was acted on would be asked for again.
#[test]
fn a_connection_that_a_hub_ends_is_cut_off_and_nothing_else() {
    run(async {
        let [a, b, _] = devices();
        for reason in [
            CircuitEnd::Done,
            CircuitEnd::Refused,
            CircuitEnd::Offline,
            CircuitEnd::UnknownMachine,
            CircuitEnd::TooMany,
            CircuitEnd::MachineGone,
            CircuitEnd::Unknown,
        ] {
            for writes_first in [false, true] {
                let hub = Hub::new();
                let (mut one, mut two) = hub.meet(&a, &b).await;
                assert_eq!(one.machine_id(), b.identity.machine_id);
                assert_eq!(two.machine_id(), a.identity.machine_id);
                let talk = async {
                    one.write_all(b"spawn").await.unwrap();
                    two.read_exact(&mut [0; 5]).await.unwrap();
                    two.write_all(b"half of an ans").await.unwrap();
                    one.read_exact(&mut [0; 14]).await.unwrap();
                };
                tokio::select! {
                    () = talk => {}
                    () = hub.pass() => {}
                }
                hub.end(reason);
                let is_cut = |problem: io::Error| {
                    let text = problem.to_string();
                    assert!(
                        problem.get_ref().unwrap().is::<CutOff>(),
                        "{reason:?}: {text}"
                    );
                    assert_eq!(text, CutOff.to_string());
                };
                if writes_first {
                    is_cut(one.write_all(b"more").await.unwrap_err());
                }
                for _ in 0..3 {
                    is_cut(one.read(&mut [0; 9]).await.unwrap_err());
                    is_cut(one.write_all(b"more").await.unwrap_err());
                    is_cut(one.shutdown().await.unwrap_err());
                }
            }
        }
    });
}

/// It says so before, and nothing that comes later makes it a cut.
#[test]
fn an_end_that_was_said_stays_one() {
    run(async {
        let [a, b, _] = devices();
        let hub = Hub::new();
        let (mut one, mut two) = hub.meet(&a, &b).await;
        let talk = async {
            two.write_all(b"an answer").await.unwrap();
            two.shutdown().await.unwrap();
            let mut heard = Vec::new();
            one.read_to_end(&mut heard).await.unwrap();
            assert_eq!(heard, b"an answer");
            // The other direction is still open.
            one.write_all(b"more").await.unwrap();
            two.read_exact(&mut [0; 4]).await.unwrap();
        };
        tokio::select! {
            () = talk => {}
            () = hub.pass() => {}
        }
        hub.end(CircuitEnd::MachineGone);
        assert!(one.write_all(b"more").await.is_err());
        assert_eq!(one.read(&mut [0; 9]).await.unwrap(), 0);
    });
}

/// It has asked, said that this is all, and waits while the other one works and reads nothing.
#[test]
fn an_answer_may_take_as_long_as_it_likes() {
    run(async {
        let [a, b, _] = devices();
        let hub = Hub::new();
        let (mut one, mut two) = hub.meet(&a, &b).await;
        let ask = async {
            one.write_all(b"ask").await.unwrap();
            one.shutdown().await.unwrap();
            let mut heard = Vec::new();
            one.read_to_end(&mut heard).await.unwrap();
            assert_eq!(heard, b"answer");
        };
        let work = async {
            two.read_exact(&mut [0; 3]).await.unwrap();
            tokio::time::sleep(Duration::from_secs(120)).await;
            two.write_all(b"answer").await.unwrap();
            two.shutdown().await.unwrap();
            assert_eq!(two.read(&mut [0; 1]).await.unwrap(), 0);
        };
        tokio::select! {
            _ = async { join!(ask, work) } => {}
            () = hub.pass() => {}
        }
    });
}

/// A person who reads it is under attack, or isn't, and neither side can know.
#[test]
fn no_failure_says_that_a_new_key_should_be_trusted() {
    run(async {
        let [a, b, c] = devices();
        let text = |made: Made| why(made).to_string();
        // An honest machine with a new key, and one of another version.
        let (one, two) = duplex(1 << 16);
        let (one, two) = join!(a.connect(one, &b), c.accept(two, &a));
        let of_new_key = [text(one), text(two)];
        // A hub that says so itself, in seven bytes that anybody can write.
        let (one, mut two) = duplex(1 << 16);
        two.write_all(&[21, 3, 3, 0, 2, 2, 49]).await.unwrap();
        let of_hub = text(a.connect(one, &b).await);
        for text in of_new_key.iter().chain([&of_hub]) {
            assert!(
                text.contains("came through the hub, which can make it up"),
                "{text}"
            );
            assert!(
                !text.contains("trust --") && !text.contains("another key"),
                "{text}"
            );
        }
    });
}

#[test]
fn no_connection_goes_on_from_an_earlier_one() {
    run(async {
        let [a, b, _] = devices();
        let meant = meant(&a.identity.fingerprint(), &b.identity.fingerprint());
        let mut config = client(&a.key, &b.trusted(), meant);
        // Unlike ours, this one would.
        config.resumption = Resumption::in_memory_sessions(8);
        config.enable_early_data = true;
        let config = Arc::new(config);
        for _ in 0..2 {
            let (one, two) = duplex(1 << 16);
            let one = TlsConnector::from(config.clone()).connect("b".try_into().unwrap(), one);
            let one = async {
                let mut one = one.await.unwrap();
                assert_eq!(one.read_u8().await.unwrap(), TAKEN);
                one
            };
            let (one, two) = join!(one, b.accept(two, &a));
            two.unwrap();
            let tls: &ClientConnection = one.get_ref().1;
            assert_eq!(tls.handshake_kind(), Some(HandshakeKind::Full));
            assert_eq!(tls.tls13_tickets_received(), 0);
        }
    });
}
