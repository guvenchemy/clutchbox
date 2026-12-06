/// Splits an H.264 Annex-B byte stream (`00 00 01` or `00 00 00 01` start codes) into raw NAL units.
pub fn split_annexb_nals(data: &[u8]) -> Vec<&[u8]> {
    let mut starts: Vec<(usize, usize)> = Vec::new(); // (start_code_pos, nal_payload_pos)
    let mut i = 0usize;

    while i + 2 < data.len() {
        if data[i] == 0x00 && data[i + 1] == 0x00 {
            if i + 3 < data.len() && data[i + 2] == 0x00 && data[i + 3] == 0x01 {
                starts.push((i, i + 4));
                i += 4;
                continue;
            } else if data[i + 2] == 0x01 {
                starts.push((i, i + 3));
                i += 3;
                continue;
            }
        }
        i += 1;
    }

    let mut nals = Vec::with_capacity(starts.len());
    for idx in 0..starts.len() {
        let payload_start = starts[idx].1;
        let payload_end = if idx + 1 < starts.len() {
            starts[idx + 1].0
        } else {
            data.len()
        };
        if payload_start < payload_end {
            nals.push(&data[payload_start..payload_end]);
        }
    }
    nals
}

/// Returns the H.264 `nal_unit_type` (lower 5 bits of the first NAL byte).
pub fn h264_nal_type(nal: &[u8]) -> Option<u8> {
    nal.first().map(|b| b & 0x1F)
}

/// Returns true if an Annex-B frame contains an H.264 IDR keyframe slice (NAL type 5).
pub fn contains_h264_idr(annexb: &[u8]) -> bool {
    split_annexb_nals(annexb)
        .into_iter()
        .any(|nal| h264_nal_type(nal) == Some(5))
}

/// Extracts the first H.264 SPS (NAL type 7) and PPS (NAL type 8) found across a sequence of Annex-B packets.
pub fn extract_h264_sps_pps<'a, I>(packets: I) -> Option<(Vec<u8>, Vec<u8>)>
where
    I: IntoIterator<Item = &'a [u8]>,
{
    let mut sps: Option<Vec<u8>> = None;
    let mut pps: Option<Vec<u8>> = None;

    for pkt in packets {
        for nal in split_annexb_nals(pkt) {
            match h264_nal_type(nal) {
                Some(7) if sps.is_none() => sps = Some(nal.to_vec()),
                Some(8) if pps.is_none() => pps = Some(nal.to_vec()),
                _ => {}
            }
            if sps.is_some() && pps.is_some() {
                return Some((sps.unwrap(), pps.unwrap()));
            }
        }
    }
    None
}

/// Converts an H.264 Annex-B sample into AVCC (4-byte big-endian length-prefixed) format for MP4 `mdat`.
/// Strips Access Unit Delimiters (type 9) and out-of-band SPS/PPS (types 7/8, already stored in `avcC`).
pub fn annexb_to_avcc(annexb: &[u8]) -> Vec<u8> {
    let nals = split_annexb_nals(annexb);
    let mut out = Vec::with_capacity(annexb.len());
    for nal in nals {
        match h264_nal_type(nal) {
            Some(7 | 8 | 9) | None => continue,
            Some(_) => {
                let len = nal.len() as u32;
                out.extend_from_slice(&len.to_be_bytes());
                out.extend_from_slice(nal);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_annexb_and_converts_to_avcc() {
        let mut frame = Vec::new();
        frame.extend_from_slice(&[0, 0, 0, 1, 0x67, 0x64, 0x00, 0x2A]); // SPS (type 7)
        frame.extend_from_slice(&[0, 0, 0, 1, 0x68, 0xEB, 0xE3, 0xCB]); // PPS (type 8)
        frame.extend_from_slice(&[0, 0, 1, 0x65, 0x88, 0x84, 0x01]); // IDR (type 5, 3-byte start code)

        assert!(contains_h264_idr(&frame));

        let (sps, pps) = extract_h264_sps_pps([frame.as_slice()]).expect("sps/pps");
        assert_eq!(sps, vec![0x67, 0x64, 0x00, 0x2A]);
        assert_eq!(pps, vec![0x68, 0xEB, 0xE3, 0xCB]);

        let avcc = annexb_to_avcc(&frame);
        assert_eq!(avcc, vec![0, 0, 0, 4, 0x65, 0x88, 0x84, 0x01]);
    }
}
