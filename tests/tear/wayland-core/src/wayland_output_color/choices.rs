// SPDX-License-Identifier: MIT

use tear_host::Choice;

use super::{
    OutputColorAction, OutputTarget,
    color::{FrogPreset, IccKind, ParametricKind},
    output_mgmt::WlrConfigScenario,
};

pub(super) fn all() -> Vec<Choice<OutputColorAction>> {
    let mut out = Vec::new();
    append_output_mgmt(&mut out);
    append_gamma(&mut out);
    append_color(&mut out);
    out
}

fn append_output_mgmt(out: &mut Vec<Choice<OutputColorAction>>) {
    for scenario in [
        WlrConfigScenario::ApplyTransformsAndScale,
        WlrConfigScenario::TestValidNoMutate,
        WlrConfigScenario::StaleSerialCancel { apply: false },
        WlrConfigScenario::StaleSerialCancel { apply: true },
        WlrConfigScenario::DisableSecondary,
        WlrConfigScenario::DisableAllHeads,
        WlrConfigScenario::ReenableAllHeads,
        WlrConfigScenario::EnableAdaptiveSyncVrrCapable,
        WlrConfigScenario::EnableAdaptiveSyncUnsupported,
        WlrConfigScenario::CustomModeValid,
        WlrConfigScenario::DestroyWithoutCommit,
    ] {
        out.push(Choice::exact(OutputColorAction::WlrConfig(scenario)).weight(2));
    }
    out.push(Choice::exact(OutputColorAction::ToggleHotplugDp2).weight(2));
}

fn append_gamma(out: &mut Vec<Choice<OutputColorAction>>) {
    for peer in [0usize, 1usize] {
        for target in [OutputTarget::Dp1, OutputTarget::Hdmi1] {
            out.push(Choice::exact(OutputColorAction::GammaAcquire { peer, target }).weight(3));
            out.push(Choice::exact(OutputColorAction::GammaUploadValid { peer, target }).weight(2));
            out.push(Choice::exact(OutputColorAction::GammaRelease { peer, target }).weight(2));
        }
        out.push(Choice::exact(OutputColorAction::GammaDisconnectPeer {
            peer,
        }));
    }
    for target in [OutputTarget::Dp1, OutputTarget::Hdmi1] {
        out.push(Choice::exact(OutputColorAction::GammaProbeInvalidSize {
            target,
        }));
        out.push(Choice::exact(OutputColorAction::SetOutputHdr {
            target,
            enabled: true,
        }));
        out.push(Choice::exact(OutputColorAction::SetOutputHdr {
            target,
            enabled: false,
        }));
    }
    out.push(Choice::exact(OutputColorAction::SetNightLight {
        enabled: true,
        kelvin: 3400,
    }));
    out.push(Choice::exact(OutputColorAction::SetNightLight {
        enabled: false,
        kelvin: 6500,
    }));
}

fn append_color(out: &mut Vec<Choice<OutputColorAction>>) {
    for kind in [
        ParametricKind::SdrGamma22,
        ParametricKind::HdrPqBt2020,
        ParametricKind::HdrHlg,
        ParametricKind::WindowsScrgb,
        ParametricKind::WindowsBt2100,
    ] {
        out.push(Choice::exact(OutputColorAction::ColorParametric(kind)).weight(2));
    }
    for kind in [
        IccKind::ValidSrgb,
        IccKind::ValidDisplayP3,
        IccKind::CorruptPayload,
    ] {
        out.push(Choice::exact(OutputColorAction::ColorIcc(kind)).weight(2));
    }
    for target in [OutputTarget::Dp1, OutputTarget::Hdmi1] {
        out.push(Choice::exact(OutputColorAction::ColorQueryOutput { target }).weight(2));
    }
    for preset in [
        FrogPreset::SrgbRec709,
        FrogPreset::PqBt2020Hdr,
        FrogPreset::ScrgbLinear,
    ] {
        out.push(Choice::exact(OutputColorAction::ColorFrog(preset)).weight(2));
    }
    out.push(Choice::exact(OutputColorAction::ColorDestroySurface));
    out.push(Choice::exact(OutputColorAction::ColorReconnectClient));
}
