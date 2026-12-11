use super::normalized_samples;

pub(super) fn estimate_samples(mime: &str, bytes: &[u8]) -> Option<u64> {
    let samples = match mime {
        "audio/wav" => wave_samples(bytes).or_else(|| super::wav::streamed_sample_count(bytes)),
        "audio/mpeg" => mpeg_samples(bytes),
        "audio/mp4" => mp4_samples(bytes),
        "audio/ogg" => ogg_samples(bytes),
        "audio/webm" => webm_samples(bytes),
        _ => None,
    }?;
    (samples > 0).then_some(samples)
}

fn wave_samples(bytes: &[u8]) -> Option<u64> {
    let riff = bytes.strip_prefix(b"RIFF")?;
    let size = u32::from_le_bytes(riff.first_chunk().copied()?) as usize;
    let mut chunks = riff.get(4..)?.get(..size)?.strip_prefix(b"WAVE")?;
    let mut byte_rate = None;
    let mut data_size = None;
    while let Some(header) = chunks.first_chunk::<8>() {
        let size = u32::from_le_bytes(header[4..].try_into().ok()?) as usize;
        let (payload, rest) = chunks.get(8..)?.split_at_checked(size)?;
        match &header[..4] {
            b"fmt " => byte_rate = Some(u32::from_le_bytes(payload.get(8..12)?.try_into().ok()?)),
            b"data" => data_size = Some(size),
            _ => {}
        }
        if let (Some(byte_rate), Some(data_size)) = (byte_rate, data_size) {
            if byte_rate == 0 {
                return None;
            }
            return Some(normalized_samples(
                data_size as u64,
                /*numerator*/ 1,
                byte_rate,
            ));
        }
        chunks = rest.get(size % 2..)?;
    }
    None
}

fn mpeg_samples(mut bytes: &[u8]) -> Option<u64> {
    if bytes.starts_with(b"ID3") {
        let size = bytes.get(6..10)?.iter().try_fold(0usize, |size, &byte| {
            (byte < 128).then_some((size << 7) | usize::from(byte))
        })?;
        let footer = usize::from(bytes[3] == 4 && bytes[5] & 0x10 != 0) * 10;
        bytes = bytes.get(10 + size + footer..)?;
    }
    if bytes.len() >= 128 && bytes[bytes.len() - 128..].starts_with(b"TAG") {
        bytes = &bytes[..bytes.len() - 128];
    }
    if let Some((tag, footer)) = bytes.split_at_checked(bytes.len().saturating_sub(32))
        && footer.starts_with(b"APETAGEX")
    {
        let size = u32::from_le_bytes(footer.get(12..16)?.try_into().ok()?) as usize;
        let size_before_footer = size.checked_sub(32)?;
        bytes = tag.get(..tag.len().checked_sub(size_before_footer)?)?;
        if let Some(header) = bytes.len().checked_sub(32)
            && bytes[header..].starts_with(b"APETAGEX")
        {
            bytes = &bytes[..header];
        }
    }
    let mut samples = 0u64;
    let mut sample_rate = None;
    while !bytes.is_empty() {
        let &[sync, version_layer, rates, _] = bytes.first_chunk()?;
        let version = (version_layer >> 3) & 3;
        let layer = (version_layer >> 1) & 3;
        if sync != 0xff || version_layer & 0xe0 != 0xe0 || version == 1 || layer != 1 {
            return None;
        }
        let rate = *[44_100u32, 48_000, 32_000].get(usize::from((rates >> 2) & 3))?
            / match version {
                3 => 1,
                2 => 2,
                _ => 4,
            };
        if *sample_rate.get_or_insert(rate) != rate {
            return None;
        }
        let bitrate = if version == 3 {
            [
                0u32, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 0,
            ]
        } else {
            [
                0u32, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, 0,
            ]
        }[usize::from(rates >> 4)];
        if bitrate == 0 {
            return None;
        }
        let frame_samples = if version == 3 { 1152 } else { 576 };
        let frame_size = (frame_samples / 8) * bitrate * 1000 / rate + u32::from((rates >> 1) & 1);
        bytes = bytes.get(frame_size as usize..)?;
        samples += u64::from(frame_samples);
    }
    Some(normalized_samples(
        samples,
        /*numerator*/ 1,
        sample_rate?,
    ))
}

fn mp4_samples(bytes: &[u8]) -> Option<u64> {
    let movie = mp4_boxes(bytes).find_map(|(name, data)| (name == b"moov").then_some(data))?;
    let header = mp4_boxes(movie)
        .filter_map(|(name, data)| (name == b"trak").then_some(data))
        .find_map(|track| {
            let media =
                mp4_boxes(track).find_map(|(name, data)| (name == b"mdia").then_some(data))?;
            let handler =
                mp4_boxes(media).find_map(|(name, data)| (name == b"hdlr").then_some(data))?;
            if handler.get(8..12)? != b"soun" {
                return None;
            }
            mp4_boxes(media).find_map(|(name, data)| (name == b"mdhd").then_some(data))
        })?;
    let (rate, samples, unspecified) = match *header.first()? {
        0 => (
            u32::from_be_bytes(header.get(12..16)?.try_into().ok()?),
            u64::from(u32::from_be_bytes(header.get(16..20)?.try_into().ok()?)),
            u64::from(u32::MAX),
        ),
        1 => (
            u32::from_be_bytes(header.get(20..24)?.try_into().ok()?),
            u64::from_be_bytes(header.get(24..32)?.try_into().ok()?),
            u64::MAX,
        ),
        _ => return None,
    };
    (samples != unspecified && rate != 0)
        .then(|| normalized_samples(samples, /*numerator*/ 1, rate))
}

fn mp4_boxes(mut bytes: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    std::iter::from_fn(move || {
        let header = bytes.first_chunk::<8>()?;
        let len = u32::from_be_bytes(header[..4].try_into().ok()?);
        let (prefix, len) = match len {
            0 => (8, bytes.len()),
            1 => (
                16,
                usize::try_from(u64::from_be_bytes(bytes.get(8..16)?.try_into().ok()?)).ok()?,
            ),
            _ => (8, len as usize),
        };
        let payload = bytes.get(prefix..len)?;
        bytes = bytes.get(len..)?;
        Some((&header[4..], payload))
    })
}

fn ogg_samples(mut bytes: &[u8]) -> Option<u64> {
    let mut format = None;
    let mut granule = None;
    while let Some(header) = bytes.first_chunk::<27>() {
        if &header[..5] != b"OggS\0" {
            return None;
        }
        let serial = u32::from_le_bytes(header[14..18].try_into().ok()?);
        let lacing = bytes.get(27..27 + usize::from(header[26]))?;
        let size = lacing.iter().map(|&len| usize::from(len)).sum::<usize>();
        let end = 27 + lacing.len() + size;
        let body = bytes.get(27 + lacing.len()..end)?;
        match format {
            None if body.starts_with(b"OpusHead") => {
                let skip = u16::from_le_bytes(body.get(10..12)?.try_into().ok()?);
                format = Some((serial, 48_000, u64::from(skip)));
            }
            None if body.starts_with(b"\x01vorbis") => {
                let rate = u32::from_le_bytes(body.get(12..16)?.try_into().ok()?);
                format = Some((serial, rate, 0));
            }
            Some((stream, _, _)) if stream != serial => return None,
            Some(_) => {}
            None => return None,
        }
        let page_granule = u64::from_le_bytes(header[6..14].try_into().ok()?);
        if page_granule != u64::MAX {
            granule = Some(page_granule);
        }
        bytes = bytes.get(end..)?;
    }
    let (_, rate, skip) = format?;
    if !bytes.is_empty() || rate == 0 {
        return None;
    }
    Some(normalized_samples(
        granule?.checked_sub(skip)?,
        /*numerator*/ 1,
        rate,
    ))
}

fn webm_samples(bytes: &[u8]) -> Option<u64> {
    let mut bytes = bytes;
    ebml_element(&mut bytes, 0x1a45_dfa3)?;
    let mut segment = ebml_element(&mut bytes, 0x1853_8067)?;
    let info = ebml_element(&mut segment, 0x1549_a966)?;
    let mut scale_fields = info;
    let scale = ebml_element(&mut scale_fields, 0x2a_d7b1)
        .filter(|value| !value.is_empty() && value.len() <= 8)
        .map_or(1_000_000, |value| {
            value
                .iter()
                .fold(0, |acc, &byte| (acc << 8) | u64::from(byte))
        });
    let mut duration_fields = info;
    let duration = match ebml_element(&mut duration_fields, 0x4489)? {
        [a, b, c, d] => f64::from(f32::from_be_bytes([*a, *b, *c, *d])),
        value => f64::from_be_bytes(value.try_into().ok()?),
    };
    (duration.is_finite() && duration > 0.0 && scale > 0).then(|| {
        (duration * scale as f64 / 1e9 * super::RESPONSES_SAMPLE_RATE as f64).ceil() as u64
    })
}

fn ebml_element<'a>(bytes: &mut &'a [u8], wanted: u64) -> Option<&'a [u8]> {
    while !bytes.is_empty() {
        let (id, _) = ebml_integer(bytes, /*strip_marker*/ false)?;
        let (size, width) = ebml_integer(bytes, /*strip_marker*/ true)?;
        let size = if size == (1 << (7 * width)) - 1 {
            // An unknown-size segment ends at EOF. Other unknown sizes cannot be skipped.
            (id == 0x1853_8067).then_some(bytes.len())?
        } else {
            usize::try_from(size).ok()?
        };
        let value = bytes.get(..size)?;
        *bytes = bytes.get(size..)?;
        if id == wanted {
            return Some(value);
        }
    }
    None
}

fn ebml_integer(bytes: &mut &[u8], strip_marker: bool) -> Option<(u64, u32)> {
    let first = *bytes.first()?;
    let width = first.leading_zeros() + 1;
    let (number, rest) = bytes.split_at_checked(width as usize)?;
    if width > 8 {
        return None;
    }
    *bytes = rest;
    let first = if strip_marker {
        first ^ (1 << (8 - width))
    } else {
        first
    };
    Some((
        number[1..]
            .iter()
            .fold(u64::from(first), |acc, &byte| (acc << 8) | u64::from(byte)),
        width,
    ))
}
