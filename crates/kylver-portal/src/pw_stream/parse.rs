// SPDX-License-Identifier: MIT

use super::*;

pub fn parse_video_format_pod(pod: &Pod) -> Result<ParsedVideoFormat, PwError> {
    let mut info = VideoInfoRaw::new();
    let parsed_by_spa = info.parse(pod).is_ok();

    let (_, value) = PodDeserializer::deserialize_any_from(pod.as_bytes())
        .map_err(|err| PwError::PodParse(format!("{err:?}")))?;
    let Value::Object(obj) = value else {
        return Err(PwError::PodParse("expected SPA Object pod".to_owned()));
    };
    if obj.type_ != SpaTypes::ObjectParamFormat.as_raw() {
        return Err(PwError::PodParse(format!(
            "unexpected SPA object type {}, expected ObjectParamFormat",
            obj.type_
        )));
    }

    let mut fields = FormatFields::from_spa(&info, parsed_by_spa);
    for prop in &obj.properties {
        fields.apply(prop);
    }
    fields.finish(&info, parsed_by_spa)
}

struct FormatFields {
    media_type: Option<u32>,
    media_subtype: Option<u32>,
    format_raw: Option<u32>,
    size: Option<Rectangle>,
    framerate: Fraction,
    max_framerate: Fraction,
    modifiers: Vec<u64>,
    prop_dont_fixate: bool,
}

impl FormatFields {
    fn from_spa(info: &VideoInfoRaw, parsed_by_spa: bool) -> Self {
        let format_raw: Option<u32> = if parsed_by_spa && info.format() != VideoFormat::Unknown {
            Some(info.format().as_raw())
        } else {
            None
        };
        let size: Option<Rectangle> = if parsed_by_spa && valid_size(info.size()) {
            Some(info.size())
        } else {
            None
        };
        let framerate = if parsed_by_spa && info.framerate().denom > 0 {
            info.framerate()
        } else {
            Fraction { num: 0, denom: 1 }
        };
        let max_framerate = if parsed_by_spa && info.max_framerate().denom > 0 {
            info.max_framerate()
        } else {
            Fraction { num: 0, denom: 1 }
        };
        Self {
            media_type: None,
            media_subtype: None,
            format_raw,
            size,
            framerate,
            max_framerate,
            modifiers: Vec::new(),
            prop_dont_fixate: false,
        }
    }

    fn apply(&mut self, prop: &Property) {
        match (FormatProperties(prop.key), &prop.value) {
            (FormatProperties::MediaType, value) => self.media_type = extract_id_value(value),
            (FormatProperties::MediaSubtype, value) => self.media_subtype = extract_id_value(value),
            (FormatProperties::VideoFormat, value) if self.format_raw.is_none() => {
                self.format_raw = extract_id_value(value)
            }
            (FormatProperties::VideoSize, value) if self.size.is_none() => {
                self.size = extract_rectangle_value(value)
            }
            (FormatProperties::VideoFramerate, value) => {
                if let Some(fr) = extract_fraction_value(value) {
                    self.framerate = fr;
                }
            }
            (FormatProperties::VideoMaxFramerate, value) => {
                if let Some(fr) = extract_fraction_value(value) {
                    self.max_framerate = fr;
                }
            }
            (FormatProperties::VideoModifier, value) => {
                let dont_fixate_flag =
                    PropertyFlags::from_bits_retain(spa_sys::SPA_POD_PROP_FLAG_DONT_FIXATE);
                self.prop_dont_fixate = prop.flags.contains(dont_fixate_flag);
                self.modifiers = extract_long_values(value)
                    .into_iter()
                    .map(|v| v as u64)
                    .collect();
            }
            _ => {}
        }
    }

    fn finish(
        self,
        info: &VideoInfoRaw,
        parsed_by_spa: bool,
    ) -> Result<ParsedVideoFormat, PwError> {
        let Self {
            media_type,
            media_subtype,
            format_raw,
            size,
            framerate,
            max_framerate,
            mut modifiers,
            prop_dont_fixate,
        } = self;
        if media_type != Some(MediaType::Video.as_raw())
            || media_subtype != Some(MediaSubtype::Raw.as_raw())
        {
            return Err(PwError::PodParse(
                "format pod is not MediaType::Video / MediaSubtype::Raw".to_owned(),
            ));
        }

        let spa_fmt = format_raw
            .map(VideoFormat::from_raw)
            .ok_or_else(|| PwError::PodParse("missing SPA_FORMAT_VIDEO_format".to_owned()))?;
        let format = PixelFormat::from_spa_video_format(spa_fmt).ok_or_else(|| {
            PwError::PodParse(format!("unsupported SPA video format {spa_fmt:?}"))
        })?;
        let rect =
            size.ok_or_else(|| PwError::PodParse("missing SPA_FORMAT_VIDEO_size".to_owned()))?;
        if !valid_size(rect) {
            return Err(PwError::PodParse(
                "SPA_FORMAT_VIDEO_size has zero width or height".to_owned(),
            ));
        }

        let raw_flags = info.as_raw().flags;
        let spa_has_modifier = parsed_by_spa && (raw_flags & spa_sys::SPA_VIDEO_FLAG_MODIFIER) != 0;
        if spa_has_modifier && modifiers.is_empty() {
            modifiers.push(info.modifier());
        }
        let modifier = modifiers.first().copied();
        let modifier_fixation_required = prop_dont_fixate
            || (raw_flags & spa_sys::SPA_VIDEO_FLAG_MODIFIER_FIXATION_REQUIRED) != 0;

        Ok(ParsedVideoFormat {
            format,
            width: rect.width,
            height: rect.height,
            framerate_num: framerate.num,
            framerate_denom: framerate.denom,
            max_framerate_num: max_framerate.num,
            max_framerate_denom: max_framerate.denom,
            modifier,
            modifiers,
            modifier_fixation_required,
        })
    }
}

fn valid_size(size: Rectangle) -> bool {
    size.width > 0 && size.height > 0
}

fn choice_default<T: pipewire::spa::pod::CanonicalFixedSizedPod + Copy>(
    choice: &ChoiceEnum<T>,
) -> T {
    match choice {
        ChoiceEnum::None(v)
        | ChoiceEnum::Enum { default: v, .. }
        | ChoiceEnum::Flags { default: v, .. }
        | ChoiceEnum::Range { default: v, .. }
        | ChoiceEnum::Step { default: v, .. } => *v,
    }
}

fn extract_id_value(value: &Value) -> Option<u32> {
    match value {
        Value::Id(id) => Some(id.0),
        Value::Choice(ChoiceValue::Id(Choice(_, choice))) => Some(choice_default(choice).0),
        _ => None,
    }
}

fn extract_long_values(value: &Value) -> Vec<i64> {
    match value {
        Value::Long(v) => vec![*v],
        Value::Choice(ChoiceValue::Long(Choice(_, choice_enum))) => match choice_enum {
            ChoiceEnum::None(v)
            | ChoiceEnum::Range { default: v, .. }
            | ChoiceEnum::Step { default: v, .. } => vec![*v],
            ChoiceEnum::Enum {
                default,
                alternatives,
            }
            | ChoiceEnum::Flags {
                default,
                flags: alternatives,
            } => ordered_modifiers(*default, alternatives),
        },
        _ => Vec::new(),
    }
}

fn ordered_modifiers(default: i64, alternatives: &[i64]) -> Vec<i64> {
    let mut out = Vec::with_capacity(alternatives.len().saturating_add(1));
    out.push(default);
    for &alt in alternatives {
        if !out.contains(&alt) {
            out.push(alt);
        }
    }
    out
}

fn extract_rectangle_value(value: &Value) -> Option<Rectangle> {
    match value {
        Value::Rectangle(r) => Some(*r),
        Value::Choice(ChoiceValue::Rectangle(Choice(_, choice))) => Some(choice_default(choice)),
        _ => None,
    }
}

fn extract_fraction_value(value: &Value) -> Option<Fraction> {
    match value {
        Value::Fraction(f) => Some(*f),
        Value::Choice(ChoiceValue::Fraction(Choice(_, choice))) => Some(choice_default(choice)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choice_id(raw: u32) -> Value {
        Value::Choice(ChoiceValue::Id(Choice(
            ChoiceFlags::empty(),
            ChoiceEnum::None(Id(raw)),
        )))
    }

    fn build_filtered_choice_none_format_pod() -> Vec<u8> {
        let dont_fixate = PropertyFlags::from_bits_retain(spa_sys::SPA_POD_PROP_FLAG_DONT_FIXATE);
        let obj = Object {
            type_: SpaTypes::ObjectParamFormat.as_raw(),
            id: ParamType::Format.as_raw(),
            properties: vec![
                Property::new(
                    FormatProperties::MediaType.as_raw(),
                    choice_id(MediaType::Video.as_raw()),
                ),
                Property::new(
                    FormatProperties::MediaSubtype.as_raw(),
                    choice_id(MediaSubtype::Raw.as_raw()),
                ),
                Property::new(
                    FormatProperties::VideoFormat.as_raw(),
                    choice_id(VideoFormat::BGRA.as_raw()),
                ),
                Property {
                    key: FormatProperties::VideoModifier.as_raw(),
                    flags: PropertyFlags::MANDATORY | dont_fixate,
                    value: Value::Choice(ChoiceValue::Long(Choice(
                        ChoiceFlags::empty(),
                        ChoiceEnum::Enum {
                            default: 0,
                            alternatives: vec![0, 0x0300_0000_0060_6014],
                        },
                    ))),
                },
                Property::new(
                    FormatProperties::VideoSize.as_raw(),
                    Value::Choice(ChoiceValue::Rectangle(Choice(
                        ChoiceFlags::empty(),
                        ChoiceEnum::None(Rectangle {
                            width: 3840,
                            height: 2160,
                        }),
                    ))),
                ),
                Property::new(
                    FormatProperties::VideoMaxFramerate.as_raw(),
                    Value::Choice(ChoiceValue::Fraction(Choice(
                        ChoiceFlags::empty(),
                        ChoiceEnum::Range {
                            default: Fraction { num: 60, denom: 1 },
                            min: Fraction { num: 1, denom: 1 },
                            max: Fraction { num: 60, denom: 1 },
                        },
                    ))),
                ),
            ],
        };
        serialize_pod_object(&obj).expect("serialize filtered pod")
    }

    #[test]
    fn parses_filtered_choice_none_media_type_and_subtype() {
        let bytes = build_filtered_choice_none_format_pod();
        let parsed = parse_video_format_pod(Pod::from_bytes(&bytes).expect("pod"))
            .expect("parse filtered SPA_PARAM_Format pod");
        assert_eq!(
            parsed,
            ParsedVideoFormat {
                format: PixelFormat::Argb8888,
                width: 3840,
                height: 2160,
                framerate_num: 0,
                framerate_denom: 1,
                max_framerate_num: 60,
                max_framerate_denom: 1,
                modifier: Some(0),
                modifiers: vec![0, 0x0300_0000_0060_6014],
                modifier_fixation_required: true,
            }
        );
        assert_eq!(
            parsed.min_frame_interval(144),
            Some(Duration::from_nanos(16_666_666))
        );
    }

    #[test]
    fn min_frame_interval_prefers_fixed_framerate_then_max_framerate_then_fallback() {
        let base = ParsedVideoFormat {
            format: PixelFormat::Argb8888,
            width: 3840,
            height: 2160,
            framerate_num: 30,
            framerate_denom: 1,
            max_framerate_num: 60,
            max_framerate_denom: 1,
            modifier: None,
            modifiers: Vec::new(),
            modifier_fixation_required: false,
        };
        assert_eq!(
            base.min_frame_interval(144),
            Some(Duration::from_nanos(33_333_333))
        );

        let variable = ParsedVideoFormat {
            framerate_num: 0,
            framerate_denom: 1,
            ..base.clone()
        };
        assert_eq!(
            variable.min_frame_interval(144),
            Some(Duration::from_nanos(16_666_666))
        );

        let uncapped = ParsedVideoFormat {
            framerate_num: 0,
            framerate_denom: 1,
            max_framerate_num: 0,
            max_framerate_denom: 1,
            ..base
        };
        assert_eq!(
            uncapped.min_frame_interval(144),
            Some(Duration::from_nanos(6_944_444))
        );
        assert_eq!(uncapped.min_frame_interval(0), None);
    }
}
