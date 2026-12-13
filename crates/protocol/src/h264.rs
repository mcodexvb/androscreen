//! Small helpers for H.264 Annex-B bitstreams.

/// NAL unit types we care about.
pub mod nal {
    pub const IDR: u8 = 5;
    pub const SPS: u8 = 7;
    pub const PPS: u8 = 8;
}

/// Splits an Annex-B buffer into NAL units. Each returned slice includes its
/// start code (3 or 4 bytes), so the pieces can be concatenated back.
pub fn split_nals(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            // Include a leading zero for 4-byte start codes.
            let s = if i > 0 && data[i - 1] == 0 { i - 1 } else { i };
            starts.push(s);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut out = Vec::with_capacity(starts.len());
    for (k, &s) in starts.iter().enumerate() {
        let e = starts.get(k + 1).copied().unwrap_or(data.len());
        out.push(&data[s..e]);
    }
    out
}

/// NAL type of a unit returned by [`split_nals`].
pub fn nal_type(unit: &[u8]) -> Option<u8> {
    let mut i = 0;
    while i < unit.len() && unit[i] == 0 {
        i += 1;
    }
    // unit[i] is the 0x01 of the start code.
    unit.get(i + 1).map(|b| b & 0x1f)
}

/// Separates SPS/PPS from the rest of an access unit.
///
/// Returns `(parameter_sets, rest, is_idr)`. Android's `MediaCodec` wants the
/// parameter sets in their own buffer flagged as codec config.
pub fn split_parameter_sets(data: &[u8]) -> (Vec<u8>, Vec<u8>, bool) {
    let mut params = Vec::new();
    let mut rest = Vec::new();
    let mut idr = false;
    for unit in split_nals(data) {
        match nal_type(unit) {
            Some(nal::SPS) | Some(nal::PPS) => params.extend_from_slice(unit),
            Some(t) => {
                idr |= t == nal::IDR;
                rest.extend_from_slice(unit);
            }
            None => {}
        }
    }
    (params, rest, idr)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_mixed_start_codes() {
        let data = [
            0, 0, 0, 1, 0x67, 0xaa, // SPS, 4-byte start code
            0, 0, 1, 0x68, 0xbb, // PPS, 3-byte start code
            0, 0, 0, 1, 0x65, 0xcc, 0xdd, // IDR slice
        ];
        let units = split_nals(&data);
        assert_eq!(units.len(), 3);
        assert_eq!(
            units
                .iter()
                .map(|u| nal_type(u).unwrap())
                .collect::<Vec<_>>(),
            [7, 8, 5]
        );
        assert_eq!(units.concat(), data);

        let (params, rest, idr) = split_parameter_sets(&data);
        assert_eq!(params, [0, 0, 0, 1, 0x67, 0xaa, 0, 0, 1, 0x68, 0xbb]);
        assert_eq!(rest, [0, 0, 0, 1, 0x65, 0xcc, 0xdd]);
        assert!(idr);
    }

    #[test]
    fn non_idr_frame_has_no_params() {
        let data = [0, 0, 0, 1, 0x41, 1, 2];
        let (params, rest, idr) = split_parameter_sets(&data);
        assert!(params.is_empty());
        assert_eq!(rest, data);
        assert!(!idr);
    }
}
