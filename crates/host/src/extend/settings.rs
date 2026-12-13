//! Editing VDD's `vdd_settings.xml` resolution list.
//!
//! Plain text edits keep the user's formatting and comments intact.

/// Returns the XML with a `<resolution>` entry for `width`x`height` added, or
/// `None` if that resolution is already listed (or the file has no
/// `<resolutions>` section to add to).
#[cfg_attr(not(windows), allow(dead_code))]
pub fn add_resolution(xml: &str, width: u32, height: u32, refresh: u32) -> Option<String> {
    let start = xml.find("<resolutions>")?;
    let end = start + xml[start..].find("</resolutions>")?;
    let section: String = xml[start..end]
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    if section.contains(&format!("<width>{width}</width><height>{height}</height>")) {
        return None;
    }

    // Match the indentation of the closing tag.
    let line_start = xml[..end].rfind('\n').map_or(0, |i| i + 1);
    let indent: String = xml[line_start..end]
        .chars()
        .take_while(|c| c.is_whitespace())
        .collect();
    let inner = format!("{indent}    ");
    let block = format!(
        "{inner}<resolution>\n{inner}    <width>{width}</width>\n{inner}    <height>{height}</height>\n{inner}    <refresh_rate>{refresh}</refresh_rate>\n{inner}</resolution>\n"
    );
    let mut out = String::with_capacity(xml.len() + block.len());
    out.push_str(&xml[..line_start]);
    out.push_str(&block);
    out.push_str(&xml[line_start..]);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "<vdd_settings>\n    <monitors>\n        <count>1</count>\n    </monitors>\n    <resolutions>\n        <resolution>\n            <width>1920</width>\n            <height>1080</height>\n            <refresh_rate>60</refresh_rate>\n        </resolution>\n    </resolutions>\n</vdd_settings>\n";

    #[test]
    fn adds_missing_resolution_with_matching_indent() {
        let out = add_resolution(SAMPLE, 2000, 1200, 60).unwrap();
        assert!(out.contains(
            "        <resolution>\n            <width>2000</width>\n            <height>1200</height>\n            <refresh_rate>60</refresh_rate>\n        </resolution>\n    </resolutions>"
        ));
        // Added once only.
        assert!(add_resolution(&out, 2000, 1200, 60).is_none());
    }

    #[test]
    fn existing_resolution_is_left_alone() {
        assert!(add_resolution(SAMPLE, 1920, 1080, 60).is_none());
    }

    #[test]
    fn missing_section_is_not_an_edit() {
        assert!(add_resolution("<vdd_settings/>", 2000, 1200, 60).is_none());
    }
}
