#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct H264AnnexBInspectReport {
    pub bytes: usize,
    pub frame_count: usize,
    pub nal_unit_count: usize,
    pub idr_frame_count: usize,
    pub frames_with_sps: usize,
    pub frames_with_pps: usize,
    pub first_idr_frame_index: Option<usize>,
    pub parameter_sets_available_by_first_idr: bool,
    pub frames: Vec<H264FrameInfo>,
    pub failures: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct H264FrameInfo {
    pub frame_index: usize,
    pub byte_len: usize,
    pub nal_unit_types: Vec<u8>,
    pub has_picture: bool,
    pub has_idr: bool,
    pub has_sps: bool,
    pub has_pps: bool,
}

pub fn inspect_h264_annex_b(data: &[u8]) -> H264AnnexBInspectReport {
    let access_units = split_annex_b_access_units(data);
    let mut report = H264AnnexBInspectReport {
        bytes: data.len(),
        ..H264AnnexBInspectReport::default()
    };

    for (frame_index, access_unit) in access_units.iter().enumerate() {
        let units = split_annex_b_units(access_unit);
        let nal_unit_types = units
            .iter()
            .filter_map(|unit| nal_unit_type(unit))
            .collect::<Vec<_>>();
        let has_picture = nal_unit_types
            .iter()
            .any(|unit_type| matches!(unit_type, 1 | 5));
        let has_idr = nal_unit_types.contains(&5);
        let has_sps = nal_unit_types.contains(&7);
        let has_pps = nal_unit_types.contains(&8);

        report.nal_unit_count += nal_unit_types.len();
        report.idr_frame_count += usize::from(has_idr);
        report.frames_with_sps += usize::from(has_sps);
        report.frames_with_pps += usize::from(has_pps);
        report.first_idr_frame_index = report
            .first_idr_frame_index
            .or_else(|| has_idr.then_some(frame_index + 1));
        report.frames.push(H264FrameInfo {
            frame_index: frame_index + 1,
            byte_len: access_unit.len(),
            nal_unit_types,
            has_picture,
            has_idr,
            has_sps,
            has_pps,
        });
    }

    report.frame_count = report.frames.len();
    if report.nal_unit_count == 0 {
        report
            .failures
            .push("H.264 data contained no Annex B NAL start codes".to_string());
    }
    if let Some(first_idr) = report.first_idr_frame_index {
        let frames_before_or_at_idr = &report.frames[..first_idr];
        let has_sps = frames_before_or_at_idr.iter().any(|frame| frame.has_sps);
        let has_pps = frames_before_or_at_idr.iter().any(|frame| frame.has_pps);
        report.parameter_sets_available_by_first_idr = has_sps && has_pps;
    }

    report
}
pub fn split_annex_b_access_units(data: &[u8]) -> Vec<Vec<u8>> {
    let units = split_annex_b_units(data);
    let mut frames = Vec::new();
    let mut current = Vec::new();
    let mut current_has_picture = false;

    for unit in units {
        let unit_type = nal_unit_type(&unit);
        let slice_first_mb = match unit_type {
            Some(1 | 5) => h264_first_mb_in_slice(&unit),
            _ => None,
        };
        let starts_picture = unit_type.is_some_and(|unit_type| unit_type == 1 || unit_type == 5);
        let starts_new_picture =
            starts_picture && slice_first_mb.map_or(current_has_picture, |first_mb| first_mb == 0);
        let starts_next_header = current_has_picture && matches!(unit_type, Some(6..=9));

        if starts_next_header || (starts_new_picture && current_has_picture) {
            frames.push(std::mem::take(&mut current));
            current_has_picture = false;
        }

        current.extend_from_slice(&unit);
        current_has_picture |= starts_picture;
    }

    if !current.is_empty() {
        frames.push(current);
    }

    frames
}

pub fn split_annex_b_units(data: &[u8]) -> Vec<Vec<u8>> {
    let starts = annex_b_start_codes(data);
    if starts.is_empty() {
        return Vec::new();
    }

    starts
        .iter()
        .enumerate()
        .map(|(index, &start)| {
            let end = starts.get(index + 1).copied().unwrap_or(data.len());
            data[start..end].to_vec()
        })
        .collect()
}

fn annex_b_start_codes(data: &[u8]) -> Vec<usize> {
    let mut starts = Vec::new();
    let mut index = 0;
    while index + 3 <= data.len() {
        if data[index..].starts_with(&[0, 0, 1]) {
            starts.push(index);
            index += 3;
        } else if data[index..].starts_with(&[0, 0, 0, 1]) {
            starts.push(index);
            index += 4;
        } else {
            index += 1;
        }
    }
    starts
}

fn nal_unit_type(unit: &[u8]) -> Option<u8> {
    let header = if unit.starts_with(&[0, 0, 0, 1]) {
        unit.get(4)
    } else if unit.starts_with(&[0, 0, 1]) {
        unit.get(3)
    } else {
        None
    }?;
    Some(header & 0x1F)
}

fn h264_first_mb_in_slice(unit: &[u8]) -> Option<u32> {
    let header_offset = nal_header_offset(unit)?;
    let rbsp = rbsp_without_emulation_prevention(&unit[header_offset + 1..]);
    read_unsigned_exp_golomb(&rbsp)
}

fn nal_header_offset(unit: &[u8]) -> Option<usize> {
    if unit.starts_with(&[0, 0, 0, 1]) {
        Some(4)
    } else if unit.starts_with(&[0, 0, 1]) {
        Some(3)
    } else {
        None
    }
}

fn rbsp_without_emulation_prevention(payload: &[u8]) -> Vec<u8> {
    let mut rbsp = Vec::with_capacity(payload.len());
    let mut zero_run = 0_u8;

    for &byte in payload {
        if zero_run >= 2 && byte == 0x03 {
            zero_run = 0;
            continue;
        }

        rbsp.push(byte);
        zero_run = if byte == 0 {
            zero_run.saturating_add(1)
        } else {
            0
        };
    }

    rbsp
}

fn read_unsigned_exp_golomb(data: &[u8]) -> Option<u32> {
    let mut reader = BitReader::new(data);
    let mut leading_zero_bits = 0_u32;

    while !reader.read_bit()? {
        leading_zero_bits += 1;
        if leading_zero_bits >= 32 {
            return None;
        }
    }

    let suffix = reader.read_bits(leading_zero_bits)?;
    Some((1_u32 << leading_zero_bits) - 1 + suffix)
}

struct BitReader<'a> {
    data: &'a [u8],
    bit_index: usize,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, bit_index: 0 }
    }

    fn read_bit(&mut self) -> Option<bool> {
        let byte = *self.data.get(self.bit_index / 8)?;
        let bit = (byte >> (7 - (self.bit_index % 8))) & 1;
        self.bit_index += 1;
        Some(bit != 0)
    }

    fn read_bits(&mut self, count: u32) -> Option<u32> {
        let mut value = 0_u32;
        for _ in 0..count {
            value = (value << 1) | u32::from(self.read_bit()?);
        }
        Some(value)
    }
}
