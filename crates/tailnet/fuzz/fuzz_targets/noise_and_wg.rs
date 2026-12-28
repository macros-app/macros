#![no_main]

use std::io::Cursor;

use libfuzzer_sys::fuzz_target;
use tailnet::dataplane::WgPeerTable;
use tailnet::noise::{
    Keypair, NoiseInitiator, NoiseResponder, nacl_box_open, nacl_box_seal, read_ts2021_frame,
    ts2021_prologue, wg_finish_initiator, wg_initiate, wg_respond_with_ts, write_ts2021_frame,
};

fuzz_target!(|data: &[u8]| {
    if data.len() > 16_384 {
        return;
    }

    // Deterministic static keypairs so fuzzing stays fast without hitting CSPRNG excessively.
    let cli_key = Keypair::from_secret([0x11; 32]);
    let srv_key = Keypair::from_secret([0x22; 32]);
    let prologue = ts2021_prologue(106);

    // 1. TS2021 Noise_IK responder & initiator parsing on arbitrary bytes.
    let _ = NoiseResponder::accept(&srv_key, &prologue, data, b"");
    if let Ok((init, _msg1)) =
        NoiseInitiator::initiate(cli_key.clone(), srv_key.public, &prologue, b"")
    {
        let _ = init.finish(data);
    }

    // 2. TS2021 framing decoder + round-trip.
    let mut cur = Cursor::new(data);
    let _ = read_ts2021_frame(&mut cur);
    let sample = &data[..data.len().min(2048)];
    let ftype = data.first().copied().unwrap_or(0);
    let mut framed = Vec::new();
    write_ts2021_frame(&mut framed, ftype, sample).expect("write_ts2021_frame");
    let (dec_type, dec_payload) =
        read_ts2021_frame(&mut Cursor::new(&framed)).expect("read_ts2021_frame roundtrip");
    assert_eq!(dec_type, ftype);
    assert_eq!(dec_payload.as_slice(), sample);

    // 3. NaCl crypto_box open on arbitrary bytes + seal/open round-trip.
    let _ = nacl_box_open(&srv_key.secret, &cli_key.public, data);
    if let Ok(sealed) = nacl_box_seal(&cli_key.secret, &srv_key.public, sample) {
        let opened = nacl_box_open(&srv_key.secret, &cli_key.public, &sealed)
            .expect("nacl_box_seal output must open");
        assert_eq!(opened.as_slice(), sample);
    }

    // 4. WireGuard Type 1/2/4 parsing and WgPeerTable ingestion on arbitrary bytes.
    let _ = wg_respond_with_ts(&srv_key, 1, data);
    if let Ok((wg_init, init_pkt)) = wg_initiate(cli_key.clone(), srv_key.public, 7) {
        let _ = wg_finish_initiator(wg_init, data);

        // Complete a valid handshake and test transport decapsulate on fuzz bytes + valid packet.
        if let Ok((_peer_pk, _ts, mut srv_sess, _resp)) = wg_respond_with_ts(&srv_key, 9, &init_pkt)
        {
            let _ = srv_sess.decapsulate(data);
        }
    }

    let mut table = WgPeerTable::new(srv_key);
    let _ = table.on_wg_packet(cli_key.public, data, |_| true);
});
