use std::ptr::{self, NonNull};

use bytemuck::Pod;
use objc2_core_audio::{
    AudioObjectGetPropertyData, AudioObjectPropertyAddress, AudioObjectSetPropertyData,
    kAudioDevicePropertyMute, kAudioDevicePropertyPreferredChannelsForStereo,
    kAudioDevicePropertyVolumeScalar, kAudioHardwarePropertyDefaultOutputDevice,
    kAudioObjectPropertyElementMain, kAudioObjectPropertyScopeGlobal,
    kAudioObjectPropertyScopeOutput, kAudioObjectSystemObject,
};

fn address(selector: u32, scope: u32, element: u32) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress {
        mSelector: selector,
        mScope: scope,
        mElement: element,
    }
}

fn read<T: Pod>(object: u32, property: &AudioObjectPropertyAddress) -> Option<T> {
    let mut value = T::zeroed();
    let mut size = size_of::<T>() as u32;
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            property.into(),
            0,
            ptr::null(),
            (&mut size).into(),
            NonNull::from(&mut value).cast(),
        )
    };
    (status == 0 && size as usize == size_of::<T>()).then_some(value)
}

fn set_control<T: Pod + PartialEq>(device: u32, selector: u32, channel: u32, value: T) -> bool {
    let property = address(selector, kAudioObjectPropertyScopeOutput, channel);
    match read::<T>(device, &property) {
        None => false,
        Some(current) if current == value => true,
        Some(_) => unsafe {
            AudioObjectSetPropertyData(
                device,
                (&property).into(),
                0,
                ptr::null(),
                size_of::<T>() as u32,
                NonNull::from(&value).cast(),
            ) == 0
        },
    }
}

pub fn maximize_output() {
    // Look up the current route each time, including after connecting headphones.
    let main = kAudioObjectPropertyElementMain;
    let default_output = address(
        kAudioHardwarePropertyDefaultOutputDevice,
        kAudioObjectPropertyScopeGlobal,
        main,
    );
    let Some(device) = read::<u32>(kAudioObjectSystemObject as u32, &default_output) else {
        return;
    };
    let unmuted = set_control(device, kAudioDevicePropertyMute, main, 0u32);
    let maximized = set_control(device, kAudioDevicePropertyVolumeScalar, main, 1.0f32);
    if unmuted && maximized {
        return;
    }
    let stereo = address(
        kAudioDevicePropertyPreferredChannelsForStereo,
        kAudioObjectPropertyScopeOutput,
        main,
    );
    for channel in read(device, &stereo).unwrap_or([1u32, 2]) {
        if !unmuted {
            set_control(device, kAudioDevicePropertyMute, channel, 0u32);
        }
        if !maximized {
            set_control(device, kAudioDevicePropertyVolumeScalar, channel, 1.0f32);
        }
    }
}
