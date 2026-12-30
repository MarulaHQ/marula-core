//! ISO 4217 currency table.
//!
//! Pinned edition: ISO 4217:2015, List One (current currency codes) as
//! published through the 2025 amendments (including XCG), plus ZWL retained
//! for historical documents; pinned 2026-12-30. The table is
//! **manually checked in** as source. There is no build script, parser, or
//! network access behind it. To update, edit the sorted entries below and bump
//! the pinned date in this header.
//!
//! Each entry carries the alphabetic code, the optional numeric code (kept as
//! a string so leading zeros survive), the minor-unit exponent (0..=4), and a
//! kind that separates standard fiat currencies from fund units and
//! special/precious-metal/NA units.

/// What a currency code may be used for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CurrencyKind {
    /// Standard fiat currency (e.g. USD, JPY, KWD). Allowed on documents.
    Standard,
    /// Fund or unit code (e.g. CLF, UYW, CHE, USN). Not allowed on documents.
    Fund,
    /// Precious metal, SDR, testing, no-currency, or bond-unit code (e.g.
    /// XAU, XDR, XTS, XXX, XUA). Not allowed on documents.
    Special,
}

/// One row of the ISO 4217 table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IsoCurrency {
    pub code: &'static str,
    /// ISO numeric code, zero-padded to three digits when present.
    pub numeric: Option<&'static str>,
    /// Minor-unit exponent, 0..=4.
    pub minor_units: u8,
    pub kind: CurrencyKind,
}

impl IsoCurrency {
    /// True when this code is a standard fiat currency allowed on documents.
    pub const fn is_document_allowed(&self) -> bool {
        matches!(self.kind, CurrencyKind::Standard)
    }
}

const STD: CurrencyKind = CurrencyKind::Standard;
const FUND: CurrencyKind = CurrencyKind::Fund;
const SPECIAL: CurrencyKind = CurrencyKind::Special;

const fn std_(code: &'static str, numeric: &'static str, minor_units: u8) -> IsoCurrency {
    IsoCurrency {
        code,
        numeric: Some(numeric),
        minor_units,
        kind: STD,
    }
}

const fn fund(code: &'static str, numeric: &'static str, minor_units: u8) -> IsoCurrency {
    IsoCurrency {
        code,
        numeric: Some(numeric),
        minor_units,
        kind: FUND,
    }
}

const fn special(code: &'static str, numeric: &'static str) -> IsoCurrency {
    IsoCurrency {
        code,
        numeric: Some(numeric),
        minor_units: 0,
        kind: SPECIAL,
    }
}

/// Sorted by `code`; tests enforce uniqueness and ordering.
pub static ISO_4217: &[IsoCurrency] = &[
    std_("AED", "784", 2),
    std_("AFN", "971", 2),
    std_("ALL", "008", 2),
    std_("AMD", "051", 2),
    std_("ANG", "532", 2),
    std_("AOA", "973", 2),
    std_("ARS", "032", 2),
    std_("AUD", "036", 2),
    std_("AWG", "533", 2),
    std_("AZN", "944", 2),
    std_("BAM", "977", 2),
    std_("BBD", "052", 2),
    std_("BDT", "050", 2),
    std_("BGN", "975", 2),
    std_("BHD", "048", 3),
    std_("BIF", "108", 0),
    std_("BMD", "060", 2),
    std_("BND", "096", 2),
    std_("BOB", "068", 2),
    fund("BOV", "984", 2),
    std_("BRL", "986", 2),
    std_("BSD", "044", 2),
    std_("BTN", "064", 2),
    std_("BWP", "072", 2),
    std_("BYN", "933", 2),
    std_("BZD", "084", 2),
    std_("CAD", "124", 2),
    std_("CDF", "976", 2),
    fund("CHE", "947", 2),
    std_("CHF", "756", 2),
    fund("CHW", "948", 2),
    fund("CLF", "990", 4),
    std_("CLP", "152", 0),
    std_("CNY", "156", 2),
    std_("COP", "170", 2),
    fund("COU", "970", 2),
    std_("CRC", "188", 2),
    std_("CUP", "192", 2),
    std_("CVE", "132", 2),
    std_("CZK", "203", 2),
    std_("DJF", "262", 0),
    std_("DKK", "208", 2),
    std_("DOP", "214", 2),
    std_("DZD", "012", 2),
    std_("EGP", "818", 2),
    std_("ERN", "232", 2),
    std_("ETB", "230", 2),
    std_("EUR", "978", 2),
    std_("FJD", "242", 2),
    std_("FKP", "238", 2),
    std_("GBP", "826", 2),
    std_("GEL", "981", 2),
    std_("GHS", "936", 2),
    std_("GIP", "292", 2),
    std_("GMD", "270", 2),
    std_("GNF", "324", 0),
    std_("GTQ", "320", 2),
    std_("GYD", "328", 2),
    std_("HKD", "344", 2),
    std_("HNL", "340", 2),
    std_("HTG", "332", 2),
    std_("HUF", "348", 2),
    std_("IDR", "360", 2),
    std_("ILS", "376", 2),
    std_("INR", "356", 2),
    std_("IQD", "368", 3),
    std_("IRR", "364", 2),
    std_("ISK", "352", 0),
    std_("JMD", "388", 2),
    std_("JOD", "400", 3),
    std_("JPY", "392", 0),
    std_("KES", "404", 2),
    std_("KGS", "417", 2),
    std_("KHR", "116", 2),
    std_("KMF", "174", 0),
    std_("KPW", "408", 2),
    std_("KRW", "410", 0),
    std_("KWD", "414", 3),
    std_("KYD", "136", 2),
    std_("KZT", "398", 2),
    std_("LAK", "418", 2),
    std_("LBP", "422", 2),
    std_("LKR", "144", 2),
    std_("LRD", "430", 2),
    std_("LSL", "426", 2),
    std_("LYD", "434", 3),
    std_("MAD", "504", 2),
    std_("MDL", "498", 2),
    std_("MGA", "969", 2),
    std_("MKD", "807", 2),
    std_("MMK", "104", 2),
    std_("MNT", "496", 2),
    std_("MOP", "446", 2),
    std_("MRU", "929", 2),
    std_("MUR", "480", 2),
    std_("MVR", "462", 2),
    std_("MWK", "454", 2),
    std_("MXN", "484", 2),
    fund("MXV", "979", 2),
    std_("MYR", "458", 2),
    std_("MZN", "943", 2),
    std_("NAD", "516", 2),
    std_("NGN", "566", 2),
    std_("NIO", "558", 2),
    std_("NOK", "578", 2),
    std_("NPR", "524", 2),
    std_("NZD", "554", 2),
    std_("OMR", "512", 3),
    std_("PAB", "590", 2),
    std_("PEN", "604", 2),
    std_("PGK", "598", 2),
    std_("PHP", "608", 2),
    std_("PKR", "586", 2),
    std_("PLN", "985", 2),
    std_("PYG", "600", 0),
    std_("QAR", "634", 2),
    std_("RON", "946", 2),
    std_("RSD", "941", 2),
    std_("RUB", "643", 2),
    std_("RWF", "646", 0),
    std_("SAR", "682", 2),
    std_("SBD", "090", 2),
    std_("SCR", "690", 2),
    std_("SDG", "938", 2),
    std_("SEK", "752", 2),
    std_("SGD", "702", 2),
    std_("SHP", "654", 2),
    std_("SLE", "925", 2),
    std_("SLL", "694", 2),
    std_("SOS", "706", 2),
    std_("SRD", "968", 2),
    std_("SSP", "728", 2),
    std_("STN", "930", 2),
    std_("SVC", "222", 2),
    std_("SYP", "760", 2),
    std_("SZL", "748", 2),
    std_("THB", "764", 2),
    std_("TJS", "972", 2),
    std_("TMT", "934", 2),
    std_("TND", "788", 3),
    std_("TOP", "776", 2),
    std_("TRY", "949", 2),
    std_("TTD", "780", 2),
    std_("TWD", "901", 2),
    std_("TZS", "834", 2),
    std_("UAH", "980", 2),
    std_("UGX", "800", 0),
    std_("USD", "840", 2),
    fund("USN", "997", 2),
    fund("UYI", "940", 0),
    std_("UYU", "858", 2),
    fund("UYW", "927", 4),
    std_("UZS", "860", 2),
    std_("VED", "926", 2),
    std_("VES", "928", 2),
    std_("VND", "704", 0),
    std_("VUV", "548", 0),
    std_("WST", "882", 2),
    std_("XAF", "950", 0),
    special("XAG", "961"),
    special("XAU", "959"),
    special("XBA", "955"),
    special("XBB", "956"),
    special("XBC", "957"),
    special("XBD", "958"),
    std_("XCD", "951", 2),
    std_("XCG", "532", 2),
    special("XDR", "960"),
    std_("XOF", "952", 0),
    special("XPD", "964"),
    std_("XPF", "953", 0),
    special("XPT", "962"),
    special("XSU", "994"),
    special("XTS", "963"),
    special("XUA", "965"),
    special("XXX", "999"),
    std_("YER", "886", 2),
    std_("ZAR", "710", 2),
    std_("ZMW", "967", 2),
    std_("ZWG", "924", 2),
    // Withdrawn from the active list in 2024 but kept so historical ZWL
    // documents remain readable and correctable without conversion.
    std_("ZWL", "932", 2),
];

/// Looks up an uppercase ISO 4217 code by binary search.
pub fn lookup(code: &str) -> Option<&'static IsoCurrency> {
    ISO_4217
        .binary_search_by_key(&code, |entry| entry.code)
        .ok()
        .map(|idx| &ISO_4217[idx])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_is_sorted_unique_and_well_formed() {
        let mut previous: Option<&str> = None;
        for entry in ISO_4217 {
            if let Some(prev) = previous {
                assert!(prev < entry.code, "not sorted/unique at {}", entry.code);
            }
            previous = Some(entry.code);
            assert_eq!(entry.code.len(), 3, "code width: {}", entry.code);
            assert!(
                entry.code.bytes().all(|b| b.is_ascii_uppercase()),
                "code shape: {}",
                entry.code
            );
            if let Some(numeric) = entry.numeric {
                assert_eq!(numeric.len(), 3, "numeric width: {}", entry.code);
                assert!(
                    numeric.bytes().all(|b| b.is_ascii_digit()),
                    "numeric shape: {}",
                    entry.code
                );
            }
            assert!(entry.minor_units <= 4, "exponent range: {}", entry.code);
            assert!(!entry.code.is_empty(), "empty code");
        }
        assert!(ISO_4217.len() > 150);
    }

    #[test]
    fn lookup_finds_codes_and_misses_unknown() {
        assert_eq!(lookup("USD").map(|c| c.numeric), Some(Some("840")));
        assert_eq!(lookup("ALL").map(|c| c.numeric), Some(Some("008")));
        assert!(lookup("ZZZ").is_none());
        assert!(lookup("usd").is_none());
    }

    #[test]
    fn required_samples_have_expected_exponents_and_kinds() {
        for (code, exp) in [
            ("USD", 2),
            ("EUR", 2),
            ("JPY", 0),
            ("KRW", 0),
            ("VND", 0),
            ("CLP", 0),
            ("ISK", 0),
            ("XOF", 0),
            ("XAF", 0),
            ("XPF", 0),
            ("BIF", 0),
            ("DJF", 0),
            ("GNF", 0),
            ("KMF", 0),
            ("PYG", 0),
            ("RWF", 0),
            ("UGX", 0),
            ("VUV", 0),
            ("KWD", 3),
            ("BHD", 3),
            ("OMR", 3),
            ("JOD", 3),
            ("TND", 3),
            ("LYD", 3),
            ("IQD", 3),
        ] {
            let entry = lookup(code).unwrap_or_else(|| panic!("missing {code}"));
            assert_eq!(entry.minor_units, exp, "{code}");
            assert_eq!(entry.kind, CurrencyKind::Standard, "{code}");
            assert!(entry.is_document_allowed(), "{code}");
        }
        for (code, exp) in [
            ("CLF", 4),
            ("UYW", 4),
            ("UYI", 0),
            ("CHE", 2),
            ("CHW", 2),
            ("COU", 2),
            ("MXV", 2),
            ("BOV", 2),
            ("USN", 2),
        ] {
            let entry = lookup(code).unwrap_or_else(|| panic!("missing {code}"));
            assert_eq!(entry.minor_units, exp, "{code}");
            assert_eq!(entry.kind, CurrencyKind::Fund, "{code}");
            assert!(!entry.is_document_allowed(), "{code}");
        }
        for code in [
            "XAU", "XAG", "XPT", "XPD", "XDR", "XTS", "XXX", "XSU", "XUA", "XBA", "XBB", "XBC",
            "XBD",
        ] {
            let entry = lookup(code).unwrap_or_else(|| panic!("missing {code}"));
            assert_eq!(entry.kind, CurrencyKind::Special, "{code}");
            assert!(!entry.is_document_allowed(), "{code}");
        }
    }
}
