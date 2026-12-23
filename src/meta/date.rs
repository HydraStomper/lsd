use super::locale::current_locale;
use crate::color::{ColoredString, Colors, Elem};
use crate::flags::{DateFlag, Flags};
use chrono::{DateTime, Duration, Local, Locale};
use chrono_humanize::HumanTime;
use std::fmt::Write;
use std::fs::Metadata;
use std::panic;
use std::time::SystemTime;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Date {
    Date(DateTime<Local>),
    Invalid,
}

// Note that this is split from the From for Metadata so we can test this one (as we can't mock Metadata)
impl From<SystemTime> for Date {
    fn from(systime: SystemTime) -> Self {
        // FIXME: This should really involve a result, but there's upstream issues in chrono. See https://github.com/chronotope/chrono/issues/110
        let res = panic::catch_unwind(|| systime.into());

        res.map_or(Date::Invalid, Date::Date)
    }
}

impl From<&Metadata> for Date {
    fn from(meta: &Metadata) -> Self {
        meta.modified()
            .expect("failed to retrieve modified date")
            .into()
    }
}

impl Date {
    pub fn render(&self, colors: &Colors, flags: &Flags) -> ColoredString {
        let date_string = self.date_string(flags);
        let elem = match self {
            Self::Date(modified) => Elem::Date(modified.timestamp()),
            Self::Invalid => Elem::InvalidDate,
        };

        colors.colorize(date_string, &elem)
    }
    fn date_string(&self, flags: &Flags) -> String {
        let locale = current_locale();

        if let Date::Date(val) = self {
            #[allow(deprecated)]
            match &flags.date {
                DateFlag::Date => val.format("%c").to_string(),
                DateFlag::Locale => format_localized(val, "%c", locale),
                DateFlag::Relative => HumanTime::from(*val - Local::now()).to_string(),
                DateFlag::Iso => {
                    // 365.2425 * 24 * 60 * 60 = 31556952 seconds per year
                    // 15778476 seconds are 6 months
                    if *val > Local::now() - Duration::seconds(15_778_476) {
                        val.format("%m-%d %R").to_string()
                    } else {
                        val.format("%F").to_string()
                    }
                }
                DateFlag::Formatted(format) => format_localized(val, format, locale),
            }
        } else {
            String::from('-')
        }
    }
}

// Chrono expands these locale-provided patterns while iterating. An empty or
// recursively expanding pattern can panic before formatting returns an error.
fn safe_locale_pattern(pattern: &str) -> bool {
    use chrono::format::{Item, StrftimeItems};
    !pattern.is_empty()
        && !has_locale_expansion(pattern)
        && !StrftimeItems::new(pattern).any(|item| item == Item::Error)
}

fn has_locale_expansion(format: &str) -> bool {
    let mut chars = format.chars();
    while let Some(ch) = chars.next() {
        if ch == '%' && matches!(chars.next(), Some('c' | 'x' | 'X' | 'r')) {
            return true;
        }
    }
    false
}

fn format_localized(date: &DateTime<Local>, format: &str, locale: Locale) -> String {
    use pure_rust_locales::locale_match;
    let patterns = [
        locale_match!(locale => LC_TIME::D_T_FMT),
        locale_match!(locale => LC_TIME::D_FMT),
        locale_match!(locale => LC_TIME::T_FMT),
        locale_match!(locale => LC_TIME::T_FMT_AMPM),
    ];
    // Only validate the expansions actually used, retaining supported formats
    // even when some other pattern in the same locale is unsupported.
    let mut chars = format.chars();
    let mut safe = true;
    while let Some(ch) = chars.next() {
        if ch == '%' {
            let index = match chars.next() {
                Some('c') => Some(0),
                Some('x') => Some(1),
                Some('X') => Some(2),
                Some('r') => Some(if patterns[3].is_empty() { 2 } else { 3 }),
                _ => None,
            };
            if let Some(index) = index {
                safe &= safe_locale_pattern(patterns[index]);
            }
        }
    }
    let mut output = String::new();
    if safe {
        let format = pad_abbreviated_names(date, format, locale, patterns[0]);
        if write!(&mut output, "{}", date.format_localized(&format, locale)).is_ok() {
            return output;
        }
        output.clear();
    }
    date.format_localized(format, Locale::POSIX).to_string()
}

/// Replaces `%b` and `%h` with the abbreviated month name for `date`, padded
/// with spaces to the widest abbreviation of the locale, so that what follows
/// the name lines up from one file to the next, as GNU `ls` does. Month
/// abbreviations such as `mai` and `janv.` in French have different widths.
/// `%c` is expanded to the locale's date and time pattern first, since it
/// usually contains a month name. Other specifiers are kept as they are.
fn pad_abbreviated_names(
    date: &DateTime<Local>,
    format: &str,
    locale: Locale,
    date_time_pattern: &str,
) -> String {
    use pure_rust_locales::locale_match;
    use unicode_width::UnicodeWidthStr;

    let mut output = String::with_capacity(format.len());
    let mut chars = format.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '%' {
            output.push(ch);
            continue;
        }
        let mut spec = String::from('%');
        while let Some(&next) = chars.peek() {
            spec.push(next);
            chars.next();
            if !"-_0^#.:123456789".contains(next) {
                break;
            }
        }
        let names: &[&str] = match spec.as_str() {
            "%b" | "%h" => locale_match!(locale => LC_TIME::ABMON),
            "%c" => {
                output.push_str(&pad_abbreviated_names(date, date_time_pattern, locale, ""));
                continue;
            }
            _ => {
                output.push_str(&spec);
                continue;
            }
        };
        let name = date.format_localized(&spec, locale).to_string();
        let width = names.iter().map(|n| n.width()).max().unwrap_or(0);
        output.push_str(&name.replace('%', "%%"));
        output.extend(std::iter::repeat_n(' ', width.saturating_sub(name.width())));
    }
    output
}

#[cfg(test)]
mod test {
    use super::{Date, format_localized, safe_locale_pattern};
    use crate::color::{Colors, ThemeOption};
    use crate::flags::{DateFlag, Flags};
    use crate::meta::locale::current_locale;
    use chrono::{DateTime, Duration, Local, Locale, TimeZone};
    use crossterm::style::{Color, Stylize};
    use std::io;
    use std::path::Path;
    use std::process::{Command, ExitStatus};
    use std::{env, fs};

    #[test]
    fn unsafe_locale_patterns_fall_back_without_panicking() {
        let date = Local.with_ymd_and_hms(2023, 10, 15, 17, 18, 32).unwrap();
        for locale in [Locale::fa_IR, Locale::my_MM] {
            for format in ["%X", "%x", "%c"] {
                assert_eq!(
                    format_localized(&date, format, locale),
                    date.format_localized(format, Locale::POSIX).to_string()
                );
            }
        }
        assert!(!safe_locale_pattern(""));
        assert!(!safe_locale_pattern("%x"));
        assert!(!safe_locale_pattern("%OH"));
        assert!(safe_locale_pattern("%%x %H"));
        assert_eq!(
            format_localized(&date, "%X", Locale::ja_JP),
            date.format_localized("%X", Locale::ja_JP).to_string()
        );
    }

    #[test]
    fn abbreviated_names_are_padded_to_the_widest_in_the_locale() {
        use unicode_width::UnicodeWidthStr;

        let may = Local.with_ymd_and_hms(2023, 5, 15, 10, 0, 0).unwrap();
        let january = Local.with_ymd_and_hms(2023, 1, 15, 10, 0, 0).unwrap();
        assert_eq!(
            format_localized(&may, "%d %b %Y", Locale::fr_FR),
            "15 mai   2023"
        );
        assert_eq!(
            format_localized(&january, "%d %b %Y", Locale::fr_FR),
            "15 janv. 2023"
        );
        assert_eq!(format_localized(&may, "%h|", Locale::fr_FR), "mai  |");

        // `%c` is expanded so that its month name is padded too, and the year
        // and time after it start in the same column.
        let column = |date: &DateTime<Local>, needle: &str| {
            let text = format_localized(date, "%c", Locale::fr_FR);
            text[..text.find(needle).unwrap()].width()
        };
        assert_eq!(column(&may, "2023"), column(&january, "2023"));
        assert_eq!(column(&may, "10:00"), column(&january, "10:00"));

        // Names that already have the same width are left as they are.
        assert_eq!(
            format_localized(&may, "%a %b %e", Locale::POSIX),
            "Mon May 15"
        );
        // Escaped percent signs and modified specifiers are not touched.
        assert_eq!(format_localized(&may, "%%b", Locale::fr_FR), "%b");
        assert_eq!(
            format_localized(&may, "%-d %Y", Locale::fr_FR),
            may.format_localized("%-d %Y", Locale::fr_FR).to_string()
        );
    }

    #[cfg(unix)]
    fn cross_platform_touch(path: &Path, date: &DateTime<Local>) -> io::Result<ExitStatus> {
        Command::new("touch")
            .arg("-t")
            .arg(date.format("%Y%m%d%H%M.%S").to_string())
            .arg(path)
            .status()
    }

    #[cfg(windows)]
    fn cross_platform_touch(path: &Path, date: &DateTime<Local>) -> io::Result<ExitStatus> {
        use std::process::Stdio;

        let copy_success = Command::new("cmd")
            .arg("/C")
            .arg("copy")
            .arg("NUL")
            .arg(path)
            .stdout(Stdio::null()) // Windows doesn't have a quiet flag
            .status()?
            .success();

        assert!(copy_success, "failed to create empty file");

        Command::new("powershell")
            .arg("-Command")
            .arg(format!(
                r#"$(Get-Item {}).lastwritetime=$(Get-Date "{}")"#,
                path.display(),
                date.to_rfc3339()
            ))
            .status()
    }

    #[test]
    fn test_an_hour_old_file_color() {
        let mut file_path = env::temp_dir();
        file_path.push("test_an_hour_old_file_color.tmp");

        #[allow(deprecated)]
        let creation_date = Local::now() - chrono::Duration::seconds(4);

        let success = cross_platform_touch(&file_path, &creation_date)
            .unwrap()
            .success();
        assert!(success, "failed to exec touch");

        let colors = Colors::new(ThemeOption::Default);
        let date = Date::from(&file_path.metadata().unwrap());
        let flags = Flags::default();

        assert_eq!(
            creation_date
                .format("%c")
                .to_string()
                .with(Color::AnsiValue(40)),
            date.render(&colors, &flags)
        );

        fs::remove_file(file_path).unwrap();
    }

    #[test]
    fn test_a_day_old_file_color() {
        let mut file_path = env::temp_dir();
        file_path.push("test_a_day_old_file_color.tmp");

        #[allow(deprecated)]
        let creation_date = Local::now() - chrono::Duration::hours(4);

        let success = cross_platform_touch(&file_path, &creation_date)
            .unwrap()
            .success();
        assert!(success, "failed to exec touch");

        let colors = Colors::new(ThemeOption::Default);
        let date = Date::from(&file_path.metadata().unwrap());
        let flags = Flags::default();

        assert_eq!(
            creation_date
                .format("%c")
                .to_string()
                .with(Color::AnsiValue(42)),
            date.render(&colors, &flags)
        );

        fs::remove_file(file_path).unwrap();
    }

    #[test]
    fn test_a_several_days_old_file_color() {
        let mut file_path = env::temp_dir();
        file_path.push("test_a_several_days_old_file_color.tmp");

        #[allow(deprecated)]
        let creation_date = Local::now() - chrono::Duration::days(2);

        let success = cross_platform_touch(&file_path, &creation_date)
            .unwrap()
            .success();
        assert!(success, "failed to exec touch");

        let colors = Colors::new(ThemeOption::Default);
        let date = Date::from(&file_path.metadata().unwrap());
        let flags = Flags::default();

        assert_eq!(
            creation_date
                .format("%c")
                .to_string()
                .with(Color::AnsiValue(36)),
            date.render(&colors, &flags)
        );

        fs::remove_file(file_path).unwrap();
    }

    #[test]
    fn test_with_relative_date() {
        let mut file_path = env::temp_dir();
        file_path.push("test_with_relative_date.tmp");

        #[allow(deprecated)]
        let creation_date = Local::now() - chrono::Duration::days(2);

        let success = cross_platform_touch(&file_path, &creation_date)
            .unwrap()
            .success();
        assert!(success, "failed to exec touch");

        let colors = Colors::new(ThemeOption::Default);
        let date = Date::from(&file_path.metadata().unwrap());

        let flags = Flags {
            date: DateFlag::Relative,
            ..Default::default()
        };

        assert_eq!(
            "2 days ago".to_string().with(Color::AnsiValue(36)),
            date.render(&colors, &flags)
        );

        fs::remove_file(file_path).unwrap();
    }

    #[test]
    fn test_with_relative_date_now() {
        let mut file_path = env::temp_dir();
        file_path.push("test_with_relative_date_now.tmp");

        let creation_date = Local::now();
        let success = cross_platform_touch(&file_path, &creation_date)
            .unwrap()
            .success();
        assert!(success, "failed to exec touch");

        let colors = Colors::new(ThemeOption::Default);
        let date = Date::from(&file_path.metadata().unwrap());

        let flags = Flags {
            date: DateFlag::Relative,
            ..Default::default()
        };

        assert_eq!(
            "now".to_string().with(Color::AnsiValue(40)),
            date.render(&colors, &flags)
        );

        fs::remove_file(file_path).unwrap();
    }

    #[test]
    fn test_iso_format_now() {
        let mut file_path = env::temp_dir();
        file_path.push("test_iso_format_now.tmp");

        let creation_date = Local::now();
        let success = cross_platform_touch(&file_path, &creation_date)
            .unwrap()
            .success();
        assert!(success, "failed to exec touch");

        let colors = Colors::new(ThemeOption::Default);
        let date = Date::from(&file_path.metadata().unwrap());

        let flags = Flags {
            date: DateFlag::Iso,
            ..Default::default()
        };

        assert_eq!(
            creation_date
                .format("%m-%d %R")
                .to_string()
                .with(Color::AnsiValue(40)),
            date.render(&colors, &flags)
        );

        fs::remove_file(file_path).unwrap();
    }

    #[test]
    fn test_iso_format_year_old() {
        let mut file_path = env::temp_dir();
        file_path.push("test_iso_format_year_old.tmp");

        #[allow(deprecated)]
        let creation_date = Local::now() - Duration::days(400);
        let success = cross_platform_touch(&file_path, &creation_date)
            .unwrap()
            .success();
        assert!(success, "failed to exec touch");

        let colors = Colors::new(ThemeOption::Default);
        let date = Date::from(&file_path.metadata().unwrap());

        let flags = Flags {
            date: DateFlag::Iso,
            ..Default::default()
        };

        assert_eq!(
            creation_date
                .format("%F")
                .to_string()
                .with(Color::AnsiValue(36)),
            date.render(&colors, &flags)
        );

        fs::remove_file(file_path).unwrap();
    }

    #[test]
    fn test_locale_format_now() {
        let mut file_path = env::temp_dir();
        file_path.push("test_locale_format_now.tmp");

        let creation_date = Local::now();
        let success = cross_platform_touch(&file_path, &creation_date)
            .unwrap()
            .success();
        assert!(success, "failed to exec touch");

        let colors = Colors::new(ThemeOption::Default);
        let date = Date::from(&file_path.metadata().unwrap());

        let flags = Flags {
            date: DateFlag::Locale,
            ..Default::default()
        };

        assert_eq!(
            format_localized(&creation_date, "%c", current_locale()).with(Color::AnsiValue(40)),
            date.render(&colors, &flags)
        );

        fs::remove_file(file_path).unwrap();
    }

    #[test]
    #[cfg(all(not(windows), target_arch = "x86_64"))]
    fn test_bad_date() {
        // 4437052 is the bad year taken from https://github.com/lsd-rs/lsd/issues/529 that we know is both
        // a) high enough to break chrono
        // b) not high enough to break SystemTime (as Duration::MAX would)
        let end_time = std::time::SystemTime::UNIX_EPOCH
            + std::time::Duration::new(4437052 * 365 * 24 * 60 * 60, 0);
        let colors = Colors::new(ThemeOption::Default);
        let date = Date::from(end_time);

        let flags = Flags {
            date: DateFlag::Date,
            ..Default::default()
        };

        assert_eq!(
            "-".to_string().with(Color::AnsiValue(36)),
            date.render(&colors, &flags)
        );
    }
}
