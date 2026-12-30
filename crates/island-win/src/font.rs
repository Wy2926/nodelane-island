use crate::Error;
use island_core::prefs::window::FontChoice;
use std::sync::Arc;
use windows::{
    Win32::Graphics::{
        DirectWrite::*,
        Gdi::{
            AddFontResourceExW, FONT_RESOURCE_CHARACTERISTICS, FR_NOT_ENUM, FR_PRIVATE,
            RemoveFontResourceExW,
        },
    },
    core::{HSTRING, Interface, Result},
};

pub(crate) fn installed(factory: &IDWriteFactory6, family: &str) -> Result<bool> {
    // SAFETY: 名称与输出槽在同步查询期间有效，只查本机已安装的字族。
    unsafe {
        let mut exists = Default::default();
        factory
            .GetSystemFontCollection(false, DWRITE_FONT_FAMILY_MODEL_WEIGHT_STRETCH_STYLE)?
            .FindFamilyName(&HSTRING::from(family), &mut 0, &mut exists)?;
        Ok(exists.as_bool())
    }
}

pub(crate) struct UserFont {
    pub family: Arc<str>,
    pub collection: Option<IDWriteFontCollection>,
    editor: Option<HSTRING>,
}

const PRIVATE: FONT_RESOURCE_CHARACTERISTICS =
    FONT_RESOURCE_CHARACTERISTICS(FR_PRIVATE.0 | FR_NOT_ENUM.0);

impl Drop for UserFont {
    fn drop(&mut self) {
        if let Some(path) = &self.editor {
            // SAFETY: 最后一个使用者只撤销本进程为 EDIT 添加的一次私有注册。
            if !unsafe { RemoveFontResourceExW(path, PRIVATE.0, None) }.as_bool() {
                tracing::warn!("无法释放正文编辑框的私有字体");
            }
        }
    }
}

impl UserFont {
    fn load(choice: &FontChoice, editor: bool) -> std::result::Result<Self, Error> {
        // SAFETY: 在后台建立不可变的 DirectWrite 集合，路径和字族名缓冲在同步调用期间有效。
        unsafe {
            let factory: IDWriteFactory6 = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            match choice {
                FontChoice::System(name) => {
                    if name.contains(char::is_control) || !installed(&factory, name)? {
                        return Err(Error::Check("系统中没有该字体"));
                    }
                    Ok(Self {
                        family: name.clone(),
                        collection: None,
                        editor: None,
                    })
                }
                FontChoice::File(path) => {
                    if !path.is_absolute() {
                        return Err(Error::Check("请选择字体文件的绝对路径"));
                    }
                    let filename = HSTRING::from(path.as_os_str());
                    let builder = factory.CreateFontSetBuilder()?;
                    builder.AddFontFile(&filename)?;
                    let fonts = factory.CreateFontCollectionFromFontSet(
                        &builder.CreateFontSet()?,
                        DWRITE_FONT_FAMILY_MODEL_WEIGHT_STRETCH_STYLE,
                    )?;
                    // 集合文件取第一个字族，由 DirectWrite 在该族内按角色字重匹配。
                    let names = fonts.GetFontFamily(0)?.GetFamilyNames()?;
                    let len = names.GetStringLength(0)? as usize;
                    let mut name = vec![0; len + 1];
                    names.GetString(0, &mut name)?;
                    let family = String::from_utf16(&name[..len])
                        .map_err(|_| Error::Check("无法读取字体文件中的字族名"))?;
                    let collection = Some(fonts.cast()?);
                    // 原生 EDIT 使用 GDI。仅它无法注册的字体仍能正常用于 DirectWrite。
                    let editor = if !editor {
                        None
                    } else if AddFontResourceExW(&filename, PRIVATE, None) == 0 {
                        tracing::warn!(?path, "正文编辑框无法加载私有字体");
                        None
                    } else {
                        Some(filename)
                    };
                    Ok(Self {
                        family: family.into(),
                        collection,
                        editor,
                    })
                }
            }
        }
    }

    pub fn resolve(choice: Option<&FontChoice>, editor: bool) -> Option<Arc<Self>> {
        let choice = choice?;
        match Self::load(choice, editor) {
            Ok(font) => Some(Arc::new(font)),
            Err(error) => {
                tracing::warn!(?choice, %error, "所选字体不可用，沿用主题字体");
                None
            }
        }
    }
}

pub fn validate_font(choice: &FontChoice) -> std::result::Result<(), Error> {
    UserFont::load(choice, false).map(drop)
}
