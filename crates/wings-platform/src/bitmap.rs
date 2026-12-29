//! Turns a bitmap from the Windows clipboard into a PNG.
//!
//! Alt+Print Screen, Paint and many older programs offer a picture only as a bitmap, which no
//! gateway takes. Windows has the encoder.

/// Encodes a BMP file as PNG. `None` if it is damaged, and always on systems other than Windows.
pub fn bmp_to_png(bmp: &[u8]) -> Option<Vec<u8>> {
    #[cfg(windows)]
    return imp::bmp_to_png(bmp).ok();
    #[cfg(not(windows))]
    {
        let _ = bmp;
        None
    }
}

#[cfg(windows)]
mod imp {
    use windows::Win32::Foundation::E_FAIL;
    use windows::Win32::Graphics::Imaging::{
        CLSID_WICImagingFactory, GUID_ContainerFormatPng, IWICImagingFactory,
        WICBitmapEncoderNoCache, WICDecodeMetadataCacheOnDemand,
    };
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        CoUninitialize, STREAM_SEEK_END, STREAM_SEEK_SET,
    };
    use windows::Win32::UI::Shell::SHCreateMemStream;
    use windows::core::Result;

    /// Balances a successful `CoInitializeEx` of this thread.
    struct Com;
    impl Drop for Com {
        fn drop(&mut self) {
            // SAFETY: made only after `CoInitializeEx` succeeded on this thread.
            unsafe { CoUninitialize() };
        }
    }

    pub(super) fn bmp_to_png(bmp: &[u8]) -> Result<Vec<u8>> {
        // SAFETY: every interface is used on this thread while COM is up (`_com` drops last), both
        // streams own their memory, and `png` is as long as the stream says.
        unsafe {
            // Refused where the thread already runs COM in another mode, which works as well.
            let _com = CoInitializeEx(None, COINIT_APARTMENTTHREADED)
                .is_ok()
                .then_some(Com);
            let factory: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let input = SHCreateMemStream(Some(bmp)).ok_or(E_FAIL)?;
            let picture = factory
                .CreateDecoderFromStream(&input, std::ptr::null(), WICDecodeMetadataCacheOnDemand)?
                .GetFrame(0)?;
            let output = SHCreateMemStream(None).ok_or(E_FAIL)?;
            let encoder = factory.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
            encoder.Initialize(&output, WICBitmapEncoderNoCache)?;
            let mut frame = None;
            encoder.CreateNewFrame(&mut frame, std::ptr::null_mut())?;
            let frame = frame.ok_or(E_FAIL)?;
            frame.Initialize(None)?;
            frame.WriteSource(&picture, std::ptr::null())?;
            frame.Commit()?;
            encoder.Commit()?;

            let mut len = 0;
            output.Seek(0, STREAM_SEEK_END, Some(&mut len))?;
            output.Seek(0, STREAM_SEEK_SET, None)?;
            let mut png = vec![0; usize::try_from(len).map_err(|_| E_FAIL)?];
            let size = u32::try_from(png.len()).map_err(|_| E_FAIL)?;
            let mut read = 0;
            output
                .Read(png.as_mut_ptr().cast(), size, Some(&mut read))
                .ok()?;
            png.truncate(read as usize);
            Ok(png)
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::bmp_to_png;

    /// Two pixels side by side, blue and red, 32 bits each and no alpha, as screenshots are.
    const BMP: &[u8] = b"BM\x3e\0\0\0\0\0\0\0\x36\0\0\0\x28\0\0\0\x02\0\0\0\x01\0\0\0\x01\0\x20\0\
        \0\0\0\0\x08\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\xff\0\0\0\0\0\xff\0";

    #[test]
    fn a_bitmap_becomes_a_solid_png_of_the_same_size() {
        let png = bmp_to_png(BMP).expect("png");
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(&png[16..24], b"\0\0\0\x02\0\0\0\x01");
        // 2 is RGB: with alpha (6) the unused fourth byte would make the picture invisible.
        assert_eq!(png[25], 2);
        assert_eq!(bmp_to_png(&BMP[..30]), None);
        assert_eq!(bmp_to_png(b""), None);
    }
}
