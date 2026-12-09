use crate::protocol::{Frame, VERSION};
use rcgen::{CertifiedKey, generate_simple_self_signed};
use rustls::{
    ClientConfig, ClientConnection, Connection, DigitallySignedStruct, Error, ServerConfig,
    ServerConnection, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{WebPkiSupportedAlgorithms, verify_tls13_signature},
    pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime},
    server::{
        ParsedCertificate,
        danger::{ClientCertVerified, ClientCertVerifier},
    },
};
use sha2::{Digest, Sha256};
use std::{
    io::{self, Read, Write},
    net::TcpStream,
    sync::Arc,
    time::Duration,
};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

pub fn fingerprint(cert: &[u8]) -> [u8; 32] {
    Sha256::digest(cert).into()
}

#[derive(Debug)]
struct Proof(WebPkiSupportedAlgorithms);
impl Proof {
    fn cert(
        &self,
        end: &CertificateDer<'_>,
        chain: &[CertificateDer<'_>],
    ) -> std::result::Result<(), Error> {
        if !chain.is_empty() {
            return Err(Error::General("unexpected certificate chain".into()));
        }
        ParsedCertificate::try_from(end).map(|_| ())
    }
}
impl ServerCertVerifier for Proof {
    fn verify_server_cert(
        &self,
        end: &CertificateDer<'_>,
        chain: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> std::result::Result<ServerCertVerified, Error> {
        self.cert(end, chain)
            .map(|_| ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, Error> {
        Err(Error::General("TLS 1.3 required".into()))
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        sig: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, Error> {
        verify_tls13_signature(message, cert, sig, &self.0)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_schemes()
    }
}
impl ClientCertVerifier for Proof {
    fn root_hint_subjects(&self) -> &[rustls::DistinguishedName] {
        &[]
    }
    fn verify_client_cert(
        &self,
        end: &CertificateDer<'_>,
        chain: &[CertificateDer<'_>],
        _: UnixTime,
    ) -> std::result::Result<ClientCertVerified, Error> {
        self.cert(end, chain)
            .map(|_| ClientCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        m: &[u8],
        c: &CertificateDer<'_>,
        s: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, Error> {
        ServerCertVerifier::verify_tls12_signature(self, m, c, s)
    }
    fn verify_tls13_signature(
        &self,
        m: &[u8],
        c: &CertificateDer<'_>,
        s: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, Error> {
        ServerCertVerifier::verify_tls13_signature(self, m, c, s)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        ServerCertVerifier::supported_verify_schemes(self)
    }
}

pub struct Identity {
    pub id: [u8; 32],
    client: Arc<ClientConfig>,
    server: Arc<ServerConfig>,
}
impl Identity {
    pub fn generate() -> Result<Vec<u8>> {
        let CertifiedKey { cert, signing_key } =
            generate_simple_self_signed(vec!["input-hop.local".into()])?;
        let cert = cert.der();
        let mut blob = (cert.len() as u32).to_be_bytes().to_vec();
        blob.extend_from_slice(cert);
        blob.extend_from_slice(&signing_key.serialize_der());
        Ok(blob)
    }
    pub fn load(blob: &[u8]) -> Result<Self> {
        if blob.len() < 4 {
            return Err("invalid identity".into());
        }
        let length = u32::from_be_bytes(blob[..4].try_into()?) as usize;
        let cert = blob.get(4..4 + length).ok_or("invalid identity")?;
        let key = PrivateKeyDer::try_from(blob[4 + length..].to_vec())?;
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let proof = Arc::new(Proof(provider.signature_verification_algorithms));
        let mut client = ClientConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .dangerous()
            .with_custom_certificate_verifier(proof.clone())
            .with_client_auth_cert(vec![cert.to_vec().into()], key.clone_key())?;
        client.resumption = rustls::client::Resumption::disabled();
        let mut server = ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .with_client_cert_verifier(proof)
            .with_single_cert(vec![cert.to_vec().into()], key)?;
        server.send_tls13_tickets = 0;
        Ok(Self {
            id: fingerprint(cert),
            client: Arc::new(client),
            server: Arc::new(server),
        })
    }
}

pub struct Packet {
    bytes: Vec<u8>,
    offset: usize,
    interleave: bool,
}

impl Packet {
    fn new(frame: &Frame, limit: usize) -> Result<Self> {
        let body = serde_json::to_vec(frame)?;
        if body.len() > limit {
            return Err("frame exceeds limit".into());
        }
        let mut bytes = (body.len() as u32).to_be_bytes().to_vec();
        bytes.extend_from_slice(&body);
        Ok(Self {
            bytes,
            offset: 0,
            interleave: false,
        })
    }
    pub fn clipboard(frame: &Frame, limit: usize) -> Result<Self> {
        let mut packet = Self::new(frame, limit)?;
        packet.interleave = true;
        Ok(packet)
    }
}

pub struct Greeting {
    pub name: String,
    pub clip: Option<[u8; 32]>,
    pub pairing_ready: bool,
}

pub struct Link {
    conn: Connection,
    socket: TcpStream,
    buffer: Vec<u8>,
    pub peer: [u8; 32],
    pub code: String,
}
impl Link {
    pub fn open(mut socket: TcpStream, identity: &Identity, server: bool) -> Result<Self> {
        socket.set_nodelay(true)?;
        socket.set_read_timeout(Some(Duration::from_secs(1)))?;
        socket.set_write_timeout(Some(Duration::from_millis(200)))?;
        let mut conn = if server {
            Connection::Server(ServerConnection::new(identity.server.clone())?)
        } else {
            Connection::Client(ClientConnection::new(
                identity.client.clone(),
                ServerName::try_from("input-hop.local")?,
            )?)
        };
        let started = std::time::Instant::now();
        while conn.is_handshaking() {
            if started.elapsed() > Duration::from_secs(2) {
                return Err("TLS handshake expired".into());
            }
            conn.complete_io(&mut socket)?;
        }
        let peer = fingerprint(
            conn.peer_certificates()
                .and_then(|chain| chain.first())
                .ok_or("missing peer key")?,
        );
        let code = u32::from_be_bytes(conn.export_keying_material(
            [0; 4],
            b"input-hop pairing v1",
            None,
        )?) % 100_000_000;
        socket.set_read_timeout(Some(Duration::from_millis(15)))?;
        Ok(Self {
            conn,
            socket,
            buffer: Vec::new(),
            peer,
            code: format!("{code:08}"),
        })
    }
    pub fn send(&mut self, frame: &Frame, limit: usize) -> Result<()> {
        let mut packet = Packet::new(frame, limit)?;
        while !self.send_step(&mut packet)? {}
        Ok(())
    }
    pub fn clipboard_timeouts(&self) -> Result<()> {
        self.socket
            .set_read_timeout(Some(Duration::from_millis(5)))?;
        self.socket
            .set_write_timeout(Some(Duration::from_millis(5)))?;
        Ok(())
    }
    pub fn send_step(&mut self, packet: &mut Packet) -> Result<bool> {
        if !self.conn.wants_write() && packet.offset < packet.bytes.len() {
            let end = (packet.offset + 16_384).min(packet.bytes.len());
            packet.offset += self
                .conn
                .writer()
                .write(&packet.bytes[packet.offset..end])?;
        }
        while self.conn.wants_write() {
            match self.conn.write_tls(&mut self.socket) {
                Ok(0) => return Err("peer stopped accepting writes".into()),
                Ok(_) => {}
                Err(error)
                    if packet.interleave
                        && matches!(
                            error.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                        ) =>
                {
                    return Ok(false);
                }
                Err(error) => return Err(error.into()),
            }
        }
        Ok(packet.offset == packet.bytes.len())
    }
    pub fn read(&mut self, limit: usize) -> Result<Option<Frame>> {
        if self.buffer.len() >= 4 {
            let size = u32::from_be_bytes(self.buffer[..4].try_into()?) as usize;
            if size > limit || size == 0 {
                return Err("invalid frame size".into());
            }
            if self.buffer.len() >= size + 4 {
                let frame = serde_json::from_slice(&self.buffer[4..size + 4])?;
                self.buffer.drain(..size + 4);
                return Ok(Some(frame));
            }
        }
        let mut buffer = [0; 8192];
        let read = match self.conn.reader().read(&mut buffer) {
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                match self.conn.read_tls(&mut self.socket) {
                    Ok(0) => return Err("peer disconnected".into()),
                    Ok(_) => {
                        self.conn.process_new_packets()?;
                        self.conn.reader().read(&mut buffer)
                    }
                    Err(error) => Err(error),
                }
            }
            result => result,
        };
        match read {
            Ok(0) => Err("peer disconnected".into()),
            Ok(size) => {
                self.buffer.extend_from_slice(&buffer[..size]);
                Ok(None)
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                Ok(None)
            }
            Err(error) => Err(error.into()),
        }
    }
    pub fn hello(&mut self, limit: usize) -> Result<Greeting> {
        let start = std::time::Instant::now();
        while start.elapsed() < Duration::from_secs(2) {
            match self.read(limit)? {
                Some(Frame::Hello {
                    version,
                    name,
                    clip,
                    pairing_ready,
                }) if version == VERSION && name.len() <= 160 => {
                    return Ok(Greeting {
                        name,
                        clip,
                        pairing_ready,
                    });
                }
                Some(Frame::Hello { .. }) => {
                    return Err("Incompatible Input Hop version or peer name".into());
                }
                Some(_) => return Err("expected session greeting".into()),
                None => {}
            }
        }
        Err("session greeting expired".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn mutual_tls_proves_both_keys_and_agrees_on_pairing_code() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = Identity::load(&Identity::generate().unwrap()).unwrap();
        let client = Identity::load(&Identity::generate().unwrap()).unwrap();
        let server_id = server.id;
        let client_id = client.id;
        let thread = std::thread::spawn(move || {
            let mut link = Link::open(listener.accept().unwrap().0, &server, true).unwrap();
            assert_eq!(link.peer, client_id);
            link.send(
                &Frame::Hello {
                    version: VERSION,
                    name: "Mac".into(),
                    clip: None,
                    pairing_ready: true,
                },
                4096,
            )
            .unwrap();
            link.code
        });
        let mut link = Link::open(TcpStream::connect(addr).unwrap(), &client, false).unwrap();
        assert_eq!(link.peer, server_id);
        let greeting = link.hello(4096).unwrap();
        assert_eq!(greeting.name, "Mac");
        assert!(greeting.pairing_ready);
        assert_eq!(link.code, thread.join().unwrap());
    }

    #[test]
    fn live_socket_without_worker_response_releases_held_input_and_reconnects_at_new_address() {
        use crate::{
            control::{FreshInput, Lease, Receiver},
            protocol::{Held, INPUT_FRAME, Input},
        };
        let server = Identity::load(&Identity::generate().unwrap()).unwrap();
        let client = Identity::load(&Identity::generate().unwrap()).unwrap();
        let old = TcpListener::bind("127.0.0.1:0").unwrap();
        let new = TcpListener::bind("127.0.0.1:0").unwrap();
        let addresses = [old.local_addr().unwrap(), new.local_addr().unwrap()];
        assert_ne!(addresses[0], addresses[1]);
        let server_id = server.id;
        let client_id = client.id;
        let thread = std::thread::spawn(move || {
            let mut link = Link::open(old.accept().unwrap().0, &server, true).unwrap();
            assert_eq!(link.peer, client_id);
            let mut receiver = Receiver::default();
            let mut fresh = FreshInput::default();
            let token = fresh.issue(0).unwrap();
            link.send(&Frame::Fresh(token), INPUT_FRAME).unwrap();
            assert!(receiver.start(11));
            for sequence in 1..=2 {
                let Frame::Event {
                    control,
                    sequence: got,
                    token,
                    event,
                } = await_frame(&mut link)
                else {
                    panic!("expected input");
                };
                assert_eq!(got, sequence);
                assert!(fresh.accepts(10, token));
                assert!(receiver.apply(control, got, event, |_| true));
                link.send(&Frame::Ack(got), INPUT_FRAME).unwrap();
            }
            let mut lease = Lease::new(0);
            let challenge = lease.challenge(500).unwrap();
            link.send(&Frame::Ping(challenge), INPUT_FRAME).unwrap();
            assert!(link.read(INPUT_FRAME).unwrap().is_none());
            assert!(lease.alive(1999));
            assert!(!lease.alive(2000));
            let mut ups = Vec::new();
            assert!(receiver.stop(|event| {
                ups.push(event);
                true
            }));
            assert!(ups.contains(&Input::Transition(Held::Key(56), false)));
            assert!(ups.contains(&Input::Transition(Held::Button(0), false)));
            assert_eq!(ups.len(), 2);
            assert!(!receiver.apply(11, 3, Input::Motion(10, 0), |_| panic!("replayed input")));
            drop(link);
            let mut link = Link::open(new.accept().unwrap().0, &server, true).unwrap();
            assert_eq!(link.peer, client_id);
            receiver.reset_sequence();
            assert!(receiver.start(1));
            link.send(&Frame::Ready(1), INPUT_FRAME).unwrap();
        });
        let mut link =
            Link::open(TcpStream::connect(addresses[0]).unwrap(), &client, false).unwrap();
        assert_eq!(link.peer, server_id);
        let Frame::Fresh(token) = await_frame(&mut link) else {
            panic!("expected freshness token");
        };
        for (index, held) in [Held::Key(56), Held::Button(0)].into_iter().enumerate() {
            let sequence = index as u64 + 1;
            link.send(
                &Frame::Event {
                    control: 11,
                    sequence,
                    token,
                    event: Input::Transition(held, true),
                },
                INPUT_FRAME,
            )
            .unwrap();
            assert!(matches!(await_frame(&mut link), Frame::Ack(value) if value == sequence));
        }
        assert!(matches!(await_frame(&mut link), Frame::Ping(_)));
        // Keep the TCP socket open while the input worker stops answering.
        let started = std::time::Instant::now();
        while link.read(INPUT_FRAME).is_ok() {
            assert!(started.elapsed() < Duration::from_secs(2));
        }
        let mut link =
            Link::open(TcpStream::connect(addresses[1]).unwrap(), &client, false).unwrap();
        assert_eq!(link.peer, server_id);
        assert!(matches!(await_frame(&mut link), Frame::Ready(1)));
        thread.join().unwrap();
    }

    #[test]
    fn both_peers_can_send_a_full_clipboard_at_the_same_time() {
        use crate::protocol::{CLIP_FRAME, CLIP_LIMIT, Revision};
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = Identity::load(&Identity::generate().unwrap()).unwrap();
        let client = Identity::load(&Identity::generate().unwrap()).unwrap();

        fn transfer(mut link: Link, local: char, remote: char) {
            link.clipboard_timeouts().unwrap();
            let text = local.to_string().repeat(CLIP_LIMIT);
            let mut packet = Packet::clipboard(
                &Frame::Clipboard(Revision::default(), Some(text)),
                CLIP_FRAME,
            )
            .unwrap();
            let start = std::time::Instant::now();
            let (mut sent, mut received) = (false, false);
            while !(sent && received) {
                assert!(start.elapsed() < Duration::from_secs(4));
                if !sent {
                    sent = link.send_step(&mut packet).unwrap();
                }
                if !received && let Some(frame) = link.read(CLIP_FRAME).unwrap() {
                    let Frame::Clipboard(_, Some(text)) = frame else {
                        panic!("unexpected clipboard frame");
                    };
                    assert_eq!(text.len(), CLIP_LIMIT);
                    assert!(text.chars().all(|character| character == remote));
                    received = true;
                }
            }
        }

        let thread = std::thread::spawn(move || {
            transfer(
                Link::open(listener.accept().unwrap().0, &server, true).unwrap(),
                'S',
                'C',
            );
        });
        transfer(
            Link::open(TcpStream::connect(address).unwrap(), &client, false).unwrap(),
            'C',
            'S',
        );
        thread.join().unwrap();
    }
    fn await_frame(link: &mut Link) -> Frame {
        let started = std::time::Instant::now();
        loop {
            assert!(started.elapsed() < Duration::from_secs(2));
            if let Some(frame) = link.read(crate::protocol::INPUT_FRAME).unwrap() {
                return frame;
            }
        }
    }
}
