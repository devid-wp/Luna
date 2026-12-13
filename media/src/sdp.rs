//! Підготовка SDP-пропозиції браузера.

/// Прибирає ICE-кандидатів з mDNS-іменами (`xxxx.local`): браузер ховає за ними
/// свою локальну адресу, а сервер їх не розв'язує. З'єднання все одно встановиться,
/// бо адресу учня сервер дізнається з першого ж STUN-запиту (peer-reflexive кандидат).
pub fn strip_mdns_candidates(sdp: &str) -> String {
    let mut out = String::with_capacity(sdp.len());
    for line in sdp.split_inclusive('\n') {
        let t = line.trim_end();
        if t.starts_with("a=candidate:")
            && t.split(' ').nth(4).is_some_and(|a| a.ends_with(".local"))
        {
            continue;
        }
        out.push_str(line);
    }
    out
}

/// Груба перевірка, що це схоже на SDP із відео: захист від сміття до розбору бібліотекою.
pub fn looks_like_offer(sdp: &str) -> bool {
    sdp.starts_with("v=0") && sdp.contains("m=video")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_only_mdns_candidates() {
        let sdp = "v=0\r\n\
a=candidate:1 1 udp 2113937151 7f1e2e57-aaaa.local 5000 typ host\r\n\
a=candidate:2 1 udp 2113937151 192.168.1.20 5001 typ host\r\n\
a=end-of-candidates\r\n";
        let out = strip_mdns_candidates(sdp);
        assert!(!out.contains(".local"));
        assert!(out.contains("192.168.1.20"));
        assert!(out.contains("a=end-of-candidates"));
    }

    #[test]
    fn offer_sanity_check() {
        assert!(looks_like_offer(
            "v=0\r\nm=video 9 UDP/TLS/RTP/SAVPF 102\r\n"
        ));
        assert!(!looks_like_offer("hello"));
        assert!(!looks_like_offer(
            "v=0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\n"
        ));
    }
}
