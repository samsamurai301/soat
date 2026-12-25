//! E-invoices a shop receives: its suppliers' bills, as Peppol BIS
//! Billing 3.0 (UBL 2.1 `Invoice` or `CreditNote`), XRechnung or the
//! XML of Factur-X / ZUGFeRD (CII `CrossIndustryInvoice`).
//!
//! [`read`] turns the XML into a [`Received`]: who sent it, what for, how
//! much and by when, with amounts in minor units of its currency. It
//! reads the business terms of EN 16931 a shop needs to check and pay a
//! bill, and lists in [`Received::problems`] what does not add up, so
//! staff see it before paying.
//!
//! ```
//! use soat_core::einvoice::{example, xml, Format};
//! use soat_core::received::read;
//!
//! let bill = read(&xml(&example(), Format::Peppol)).unwrap();
//! assert_eq!(bill.number, "INV-2026-00001");
//! assert_eq!(bill.seller.name, "Beispiel GmbH");
//! assert_eq!(bill.payable_minor, bill.gross_minor);
//! assert!(bill.problems.is_empty());
//! ```

use roxmltree::{Document as Tree, Node, ParsingOptions};

use crate::einvoice::iban_valid;
use crate::money::Currency;
use crate::peppol::ParticipantId;

/// The largest document [`read`] takes, in bytes.
pub const MAX_XML: usize = 10 * 1024 * 1024;

/// The syntax a document came in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Syntax {
    /// OASIS UBL 2.1, as Peppol BIS Billing 3.0.
    Ubl,
    /// UN/CEFACT CII, as XRechnung, Factur-X and ZUGFeRD.
    Cii,
}

impl Syntax {
    /// `ubl` or `cii`.
    pub fn name(self) -> &'static str {
        match self {
            Self::Ubl => "ubl",
            Self::Cii => "cii",
        }
    }
}

/// The seller or the buyer of a received document.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReceivedParty {
    /// BT-27 / BT-44.
    pub name: String,
    /// BT-31 / BT-48.
    pub vat_number: Option<String>,
    /// The electronic address (BT-34 / BT-49) when it is a Peppol id.
    pub endpoint: Option<ParticipantId>,
    /// The electronic address when it is an email (scheme `EM`).
    pub email: Option<String>,
    /// ISO 3166-1 alpha-2, empty when not given.
    pub country: String,
}

/// One line of a received document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceivedLine {
    /// BT-153.
    pub name: String,
    /// BT-129 as written, e.g. `3` or `1.5`.
    pub quantity: String,
    /// BT-130, e.g. `C62` (pieces) or `HUR` (hours).
    pub unit: String,
    /// BT-131: the line's net amount.
    pub net_minor: i64,
    /// BT-151, e.g. `S`.
    pub category: String,
    /// BT-152 in basis points, e.g. `1900` for 19%.
    pub rate_bps: i64,
}

/// A supplier's invoice or credit note, as read from its XML.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Received {
    pub syntax: Syntax,
    /// A credit note (type 381) rather than an invoice.
    pub credit_note: bool,
    /// BT-1.
    pub number: String,
    /// BT-2, `YYYY-MM-DD`.
    pub issue_date: String,
    /// BT-9, `YYYY-MM-DD`, when given.
    pub due_date: Option<String>,
    /// BT-5.
    pub currency: Currency,
    /// BT-10: what the shop asked its suppliers to quote.
    pub buyer_reference: String,
    /// BT-13: the shop's purchase order.
    pub order_reference: String,
    pub seller: ReceivedParty,
    pub buyer: ReceivedParty,
    pub lines: Vec<ReceivedLine>,
    /// BT-106: the sum of the lines.
    pub line_total_minor: i64,
    /// BT-109: the total without VAT.
    pub net_minor: i64,
    /// BT-110: the VAT.
    pub tax_minor: i64,
    /// BT-112: the total with VAT.
    pub gross_minor: i64,
    /// BT-115: what is left to pay.
    pub payable_minor: i64,
    /// BT-84: where to pay by transfer.
    pub iban: Option<String>,
    /// BT-20.
    pub payment_terms: String,
    /// What does not add up, by the rule a validator would name; empty
    /// when it all does.
    pub problems: Vec<String>,
}

/// Reads a received UBL or CII invoice or credit note.
///
/// # Errors
///
/// Says what is wrong, for a person to read: not XML, a DTD (never read,
/// so entities cannot expand), not an invoice in either syntax, or a
/// missing or unreadable number, date, currency or total.
pub fn read(xml: &str) -> Result<Received, String> {
    if xml.len() > MAX_XML {
        return Err(format!("an e-invoice is at most {} MB", MAX_XML >> 20));
    }
    let options = ParsingOptions {
        allow_dtd: false,
        nodes_limit: 200_000,
    };
    let tree = Tree::parse_with_options(xml.trim_start_matches('\u{feff}'), options)
        .map_err(|e| format!("not readable XML: {e}"))?;
    let root = tree.root_element();
    match root.tag_name().name() {
        "Invoice" => ubl(root, false),
        "CreditNote" => ubl(root, true),
        "CrossIndustryInvoice" => cii(root),
        other => Err(format!(
            "{other} is not an e-invoice: expected a UBL Invoice or CreditNote, or a CII CrossIndustryInvoice"
        )),
    }
}

/// The first child element named `name`, whatever its namespace.
fn child<'a, 'i>(node: Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    node.children()
        .find(|c| c.is_element() && c.tag_name().name() == name)
}

/// Every child element named `name`.
fn children<'a, 'i: 'a>(
    node: Node<'a, 'i>,
    name: &'a str,
) -> impl Iterator<Item = Node<'a, 'i>> + 'a {
    node.children()
        .filter(move |c| c.is_element() && c.tag_name().name() == name)
}

/// The element at `path` below `node`.
fn at<'a, 'i>(node: Node<'a, 'i>, path: &[&str]) -> Option<Node<'a, 'i>> {
    path.iter().try_fold(node, |n, name| child(n, name))
}

/// The trimmed text at `path`; empty when missing.
fn text(node: Node, path: &[&str]) -> String {
    at(node, path)
        .and_then(|n| n.text())
        .map(|t| t.trim().to_owned())
        .unwrap_or_default()
}

fn some(s: String) -> Option<String> {
    (!s.is_empty()).then_some(s)
}

/// A decimal amount in minor units; trailing zeros past the currency's
/// decimals are fine (`20.000` is `2000` cents).
fn minor(currency: Currency, value: &str, what: &str) -> Result<i64, String> {
    let v = value.trim();
    let v = if v.contains('.') {
        v.trim_end_matches('0').trim_end_matches('.')
    } else {
        v
    };
    let v = v.strip_prefix('+').unwrap_or(v);
    currency
        .parse_decimal(if v.is_empty() || v == "-" { "0" } else { v })
        .ok_or_else(|| format!("{what} is not an amount in {currency}: {value}"))
}

fn required(currency: Currency, node: Node, path: &[&str], what: &str) -> Result<i64, String> {
    match at(node, path).and_then(|n| n.text()) {
        Some(v) => minor(currency, v, what),
        None => Err(format!("the {what} is missing")),
    }
}

fn optional(currency: Currency, node: Node, path: &[&str], what: &str) -> Result<i64, String> {
    match at(node, path).and_then(|n| n.text()) {
        Some(v) => minor(currency, v, what),
        None => Ok(0),
    }
}

/// `19`, `19.0` or `7.5` percent in basis points.
fn bps(value: &str) -> i64 {
    let v = value.trim();
    let (whole, fraction) = v.split_once('.').unwrap_or((v, ""));
    let fraction: String = format!("{fraction:0<2}").chars().take(2).collect();
    format!("{whole}{fraction}").parse().unwrap_or(0)
}

/// An electronic address: a Peppol id or an email by its scheme.
fn address(node: Option<Node>, party: &mut ReceivedParty) {
    let Some(node) = node else { return };
    let value = node.text().unwrap_or_default().trim();
    match node.attribute("schemeID").map(str::trim) {
        Some("EM") => party.email = some(value.to_owned()),
        Some(scheme) if !value.is_empty() => {
            party.endpoint = ParticipantId::parse(&format!("{scheme}:{value}")).ok();
        }
        _ => {}
    }
}

fn currency_of(code: &str) -> Result<Currency, String> {
    if code.is_empty() {
        return Err("the currency (BT-5) is missing".into());
    }
    Currency::parse(code).map_err(|_| format!("{code} is not a currency code"))
}

fn ubl_party(node: Option<Node>) -> ReceivedParty {
    let Some(party) = node.and_then(|n| child(n, "Party")) else {
        return ReceivedParty::default();
    };
    let mut out = ReceivedParty {
        name: match text(party, &["PartyLegalEntity", "RegistrationName"]) {
            n if n.is_empty() => text(party, &["PartyName", "Name"]),
            n => n,
        },
        vat_number: children(party, "PartyTaxScheme")
            .find(|s| text(*s, &["TaxScheme", "ID"]).eq_ignore_ascii_case("VAT"))
            .and_then(|s| some(text(s, &["CompanyID"]))),
        country: text(party, &["PostalAddress", "Country", "IdentificationCode"]),
        ..ReceivedParty::default()
    };
    address(child(party, "EndpointID"), &mut out);
    out
}

fn ubl(root: Node, credit_note: bool) -> Result<Received, String> {
    let currency = currency_of(&text(root, &["DocumentCurrencyCode"]))?;
    let (line_tag, qty_tag) = if credit_note {
        ("CreditNoteLine", "CreditedQuantity")
    } else {
        ("InvoiceLine", "InvoicedQuantity")
    };
    let mut lines = Vec::new();
    for l in children(root, line_tag) {
        let qty = child(l, qty_tag);
        let tax = at(l, &["Item", "ClassifiedTaxCategory"]);
        lines.push(ReceivedLine {
            name: text(l, &["Item", "Name"]),
            quantity: qty
                .and_then(|q| q.text())
                .unwrap_or_default()
                .trim()
                .to_owned(),
            unit: qty
                .and_then(|q| q.attribute("unitCode"))
                .unwrap_or_default()
                .to_owned(),
            net_minor: required(currency, l, &["LineExtensionAmount"], "line amount")?,
            category: tax.map(|t| text(t, &["ID"])).unwrap_or_default(),
            rate_bps: tax.map_or(0, |t| bps(&text(t, &["Percent"]))),
        });
    }
    // The VAT in the document's currency (a second TaxTotal may give it
    // in the accounting currency).
    let tax = children(root, "TaxTotal")
        .filter_map(|t| child(t, "TaxAmount"))
        .find(|a| {
            a.attribute("currencyID")
                .is_none_or(|c| c == currency.as_str())
        })
        .and_then(|a| a.text())
        .map_or(Ok(0), |v| minor(currency, v, "VAT total"))?;
    let totals = child(root, "LegalMonetaryTotal").ok_or("the totals (BG-22) are missing")?;
    let means = child(root, "PaymentMeans");
    let due_date = some(text(root, &["DueDate"]))
        .or_else(|| means.and_then(|m| some(text(m, &["PaymentDueDate"]))));
    let mut out = Received {
        syntax: Syntax::Ubl,
        credit_note,
        number: text(root, &["ID"]),
        issue_date: text(root, &["IssueDate"]),
        due_date,
        currency,
        buyer_reference: text(root, &["BuyerReference"]),
        order_reference: text(root, &["OrderReference", "ID"]),
        seller: ubl_party(child(root, "AccountingSupplierParty")),
        buyer: ubl_party(child(root, "AccountingCustomerParty")),
        lines,
        line_total_minor: required(currency, totals, &["LineExtensionAmount"], "sum of lines")?,
        net_minor: required(
            currency,
            totals,
            &["TaxExclusiveAmount"],
            "total without VAT",
        )?,
        tax_minor: tax,
        gross_minor: required(currency, totals, &["TaxInclusiveAmount"], "total with VAT")?,
        payable_minor: required(currency, totals, &["PayableAmount"], "amount due")?,
        iban: children(root, "PaymentMeans")
            .find_map(|m| some(text(m, &["PayeeFinancialAccount", "ID"])))
            .map(|i| i.replace(' ', "").to_ascii_uppercase()),
        payment_terms: text(root, &["PaymentTerms", "Note"]),
        problems: Vec::new(),
    };
    let charges = optional(currency, totals, &["ChargeTotalAmount"], "charges")?;
    let allowances = optional(currency, totals, &["AllowanceTotalAmount"], "allowances")?;
    let prepaid = optional(currency, totals, &["PrepaidAmount"], "prepaid amount")?;
    let rounding = optional(currency, totals, &["PayableRoundingAmount"], "rounding")?;
    finish(&mut out, charges - allowances, prepaid - rounding)?;
    Ok(out)
}

fn cii_party(node: Option<Node>) -> ReceivedParty {
    let Some(party) = node else {
        return ReceivedParty::default();
    };
    let mut out = ReceivedParty {
        name: text(party, &["Name"]),
        vat_number: children(party, "SpecifiedTaxRegistration")
            .filter_map(|r| child(r, "ID"))
            .find(|id| id.attribute("schemeID") == Some("VA"))
            .and_then(|id| some(id.text().unwrap_or_default().trim().to_owned())),
        country: text(party, &["PostalTradeAddress", "CountryID"]),
        ..ReceivedParty::default()
    };
    for uri in children(party, "URIUniversalCommunication") {
        address(child(uri, "URIID"), &mut out);
    }
    out
}

/// `20261127` (format 102) as `2026-11-27`; other text as given.
fn date_102(node: Option<Node>) -> String {
    let d = node
        .and_then(|n| child(n, "DateTimeString"))
        .and_then(|n| n.text())
        .unwrap_or_default()
        .trim();
    if d.len() == 8 && d.bytes().all(|b| b.is_ascii_digit()) {
        format!("{}-{}-{}", &d[..4], &d[4..6], &d[6..])
    } else {
        d.to_owned()
    }
}

fn cii(root: Node) -> Result<Received, String> {
    let doc = child(root, "ExchangedDocument").ok_or("the document header is missing")?;
    let trade =
        child(root, "SupplyChainTradeTransaction").ok_or("the trade transaction is missing")?;
    let agreement = child(trade, "ApplicableHeaderTradeAgreement");
    let settlement =
        child(trade, "ApplicableHeaderTradeSettlement").ok_or("the settlement is missing")?;
    let currency = currency_of(&text(settlement, &["InvoiceCurrencyCode"]))?;
    let mut lines = Vec::new();
    for l in children(trade, "IncludedSupplyChainTradeLineItem") {
        let qty = at(l, &["SpecifiedLineTradeDelivery", "BilledQuantity"]);
        let tax = at(l, &["SpecifiedLineTradeSettlement", "ApplicableTradeTax"]);
        lines.push(ReceivedLine {
            name: text(l, &["SpecifiedTradeProduct", "Name"]),
            quantity: qty
                .and_then(|q| q.text())
                .unwrap_or_default()
                .trim()
                .to_owned(),
            unit: qty
                .and_then(|q| q.attribute("unitCode"))
                .unwrap_or_default()
                .to_owned(),
            net_minor: required(
                currency,
                l,
                &[
                    "SpecifiedLineTradeSettlement",
                    "SpecifiedTradeSettlementLineMonetarySummation",
                    "LineTotalAmount",
                ],
                "line amount",
            )?,
            category: tax.map(|t| text(t, &["CategoryCode"])).unwrap_or_default(),
            rate_bps: tax.map_or(0, |t| bps(&text(t, &["RateApplicablePercent"]))),
        });
    }
    let sums = child(
        settlement,
        "SpecifiedTradeSettlementHeaderMonetarySummation",
    )
    .ok_or("the totals (BG-22) are missing")?;
    let tax = children(sums, "TaxTotalAmount")
        .find(|a| {
            a.attribute("currencyID")
                .is_none_or(|c| c == currency.as_str())
        })
        .and_then(|a| a.text())
        .map_or(Ok(0), |v| minor(currency, v, "VAT total"))?;
    let terms = child(settlement, "SpecifiedTradePaymentTerms");
    let mut out = Received {
        syntax: Syntax::Cii,
        credit_note: text(doc, &["TypeCode"]) == "381",
        number: text(doc, &["ID"]),
        issue_date: date_102(child(doc, "IssueDateTime")),
        due_date: some(date_102(terms.and_then(|t| child(t, "DueDateDateTime")))),
        currency,
        buyer_reference: agreement
            .map(|a| text(a, &["BuyerReference"]))
            .unwrap_or_default(),
        order_reference: agreement
            .map(|a| text(a, &["BuyerOrderReferencedDocument", "IssuerAssignedID"]))
            .unwrap_or_default(),
        seller: cii_party(agreement.and_then(|a| child(a, "SellerTradeParty"))),
        buyer: cii_party(agreement.and_then(|a| child(a, "BuyerTradeParty"))),
        lines,
        line_total_minor: required(currency, sums, &["LineTotalAmount"], "sum of lines")?,
        net_minor: required(
            currency,
            sums,
            &["TaxBasisTotalAmount"],
            "total without VAT",
        )?,
        tax_minor: tax,
        gross_minor: required(currency, sums, &["GrandTotalAmount"], "total with VAT")?,
        payable_minor: required(currency, sums, &["DuePayableAmount"], "amount due")?,
        iban: children(settlement, "SpecifiedTradeSettlementPaymentMeans")
            .find_map(|m| some(text(m, &["PayeePartyCreditorFinancialAccount", "IBANID"])))
            .map(|i| i.replace(' ', "").to_ascii_uppercase()),
        payment_terms: terms.map(|t| text(t, &["Description"])).unwrap_or_default(),
        problems: Vec::new(),
    };
    let charges = optional(currency, sums, &["ChargeTotalAmount"], "charges")?;
    let allowances = optional(currency, sums, &["AllowanceTotalAmount"], "allowances")?;
    let prepaid = optional(currency, sums, &["TotalPrepaidAmount"], "prepaid amount")?;
    let rounding = optional(currency, sums, &["RoundingAmount"], "rounding")?;
    finish(&mut out, charges - allowances, prepaid - rounding)?;
    Ok(out)
}

/// Checks what must be there and what must add up (EN 16931's BR-CO
/// rules), with `adjust` the charges less allowances and `paid` the
/// prepaid amount less rounding.
fn finish(r: &mut Received, adjust: i64, paid: i64) -> Result<(), String> {
    if r.number.is_empty() {
        return Err("the invoice number (BT-1) is missing".into());
    }
    let date = r.issue_date.as_bytes();
    let iso = date.len() == 10
        && date[4] == b'-'
        && date[7] == b'-'
        && date
            .iter()
            .enumerate()
            .all(|(i, b)| i == 4 || i == 7 || b.is_ascii_digit());
    if !iso {
        return Err(format!(
            "the issue date (BT-2) is not a date: {}",
            r.issue_date
        ));
    }
    let c = r.currency;
    let mut problem = |rule: &str, what: String| r.problems.push(format!("{rule}: {what}"));
    let lines: i64 = r.lines.iter().map(|l| l.net_minor).sum();
    if r.lines.is_empty() {
        problem("BR-16", "the document has no lines".into());
    } else if lines != r.line_total_minor {
        problem(
            "BR-CO-10",
            format!(
                "the lines add up to {}, the document says {}",
                c.format(lines),
                c.format(r.line_total_minor)
            ),
        );
    }
    if r.line_total_minor + adjust != r.net_minor {
        problem(
            "BR-CO-13",
            format!(
                "the total without VAT should be {}, the document says {}",
                c.format(r.line_total_minor + adjust),
                c.format(r.net_minor)
            ),
        );
    }
    if r.net_minor + r.tax_minor != r.gross_minor {
        problem(
            "BR-CO-15",
            format!(
                "the total with VAT should be {}, the document says {}",
                c.format(r.net_minor + r.tax_minor),
                c.format(r.gross_minor)
            ),
        );
    }
    if r.gross_minor - paid != r.payable_minor {
        problem(
            "BR-CO-16",
            format!(
                "the amount due should be {}, the document says {}",
                c.format(r.gross_minor - paid),
                c.format(r.payable_minor)
            ),
        );
    }
    if r.seller.name.is_empty() {
        problem("BR-06", "the seller's name is missing".into());
    }
    if let Some(iban) = &r.iban {
        if !iban_valid(iban) {
            problem(
                "IBAN",
                format!("{iban} is not a valid IBAN; check it before paying"),
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::einvoice::{example, xml, Format};

    #[test]
    fn reads_back_what_soat_writes_in_every_format() {
        let mut doc = example();
        doc.iban = Some("DE89370400440532013000".into());
        doc.payment_terms = "14 days".into();
        doc.seller.endpoint = ParticipantId::parse("9930:DE123456789").ok();
        for format in Format::ALL {
            let r = read(&xml(&doc, format)).unwrap_or_else(|e| panic!("{format:?}: {e}"));
            let f = format!("{format:?}");
            assert_eq!(
                r.syntax,
                if format == Format::Peppol {
                    Syntax::Ubl
                } else {
                    Syntax::Cii
                }
            );
            assert!(!r.credit_note, "{f}");
            assert_eq!(r.number, doc.number, "{f}");
            assert_eq!(r.issue_date, doc.issue_date, "{f}");
            assert_eq!(r.currency, doc.currency, "{f}");
            assert_eq!(r.buyer_reference, doc.buyer_reference, "{f}");
            assert_eq!(r.seller.name, "Beispiel GmbH", "{f}");
            assert_eq!(r.seller.vat_number.as_deref(), Some("DE123456789"), "{f}");
            assert_eq!(r.seller.endpoint, doc.seller.endpoint, "{f}");
            assert_eq!(r.seller.country, "DE", "{f}");
            assert_eq!(r.buyer.name, "Stadt Musterhausen", "{f}");
            assert_eq!(
                r.buyer.email.as_deref(),
                Some("einkauf@musterhausen.de"),
                "{f}"
            );
            assert_eq!(r.lines.len(), 2, "{f}");
            assert_eq!(r.lines[0].name, "Notebook & pen", "{f}");
            assert_eq!(r.lines[0].quantity, "3", "{f}");
            assert_eq!(r.lines[0].net_minor, 2_000, "{f}");
            assert_eq!(r.lines[0].category, "S", "{f}");
            assert_eq!(r.lines[1].rate_bps, 700, "{f}");
            assert_eq!(r.line_total_minor, doc.line_total(), "{f}");
            assert_eq!(r.net_minor, doc.line_total(), "{f}");
            assert_eq!(r.tax_minor, doc.tax_total(), "{f}");
            assert_eq!(r.gross_minor, doc.grand_total(), "{f}");
            assert_eq!(r.payable_minor, doc.due(), "{f}");
            assert_eq!(r.iban.as_deref(), Some("DE89370400440532013000"), "{f}");
            assert_eq!(r.payment_terms, "14 days", "{f}");
            assert!(r.problems.is_empty(), "{f}: {:?}", r.problems);
        }
    }

    #[test]
    fn credit_notes_are_read_as_such() {
        let mut doc = example();
        doc.credit_note = true;
        doc.credits_number = Some("INV-2026-00001".into());
        for format in [Format::Peppol, Format::Cii] {
            let r = read(&xml(&doc, format)).unwrap();
            assert!(r.credit_note, "{format:?}");
            assert_eq!(r.lines.len(), 2, "{format:?}");
        }
    }

    #[test]
    fn sums_that_do_not_add_up_are_problems() {
        let out = xml(&example(), Format::Peppol)
            .replace(">34.50</cbc:PayableAmount>", ">35.50</cbc:PayableAmount>");
        let r = read(&out).unwrap();
        assert_eq!(r.problems.len(), 1, "{:?}", r.problems);
        assert!(r.problems[0].starts_with("BR-CO-16"), "{:?}", r.problems);
    }

    #[test]
    fn a_minimal_ubl_invoice_from_elsewhere() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<Invoice xmlns="urn:oasis:names:specification:ubl:schema:xsd:Invoice-2"
  xmlns:cac="urn:oasis:names:specification:ubl:schema:xsd:CommonAggregateComponents-2"
  xmlns:cbc="urn:oasis:names:specification:ubl:schema:xsd:CommonBasicComponents-2">
  <cbc:ID>F-77</cbc:ID>
  <cbc:IssueDate>2026-12-01</cbc:IssueDate>
  <cbc:DueDate>2026-12-31</cbc:DueDate>
  <cbc:DocumentCurrencyCode>EUR</cbc:DocumentCurrencyCode>
  <cac:OrderReference><cbc:ID>PO-9</cbc:ID></cac:OrderReference>
  <cac:AccountingSupplierParty><cac:Party>
    <cbc:EndpointID schemeID="0208">0123456749</cbc:EndpointID>
    <cac:PartyName><cbc:Name>Papier SA</cbc:Name></cac:PartyName>
  </cac:Party></cac:AccountingSupplierParty>
  <cac:PaymentMeans><cbc:PaymentMeansCode>58</cbc:PaymentMeansCode>
    <cac:PayeeFinancialAccount><cbc:ID>BE68 5390 0754 7034</cbc:ID></cac:PayeeFinancialAccount>
  </cac:PaymentMeans>
  <cac:TaxTotal><cbc:TaxAmount currencyID="EUR">21.00</cbc:TaxAmount></cac:TaxTotal>
  <cac:TaxTotal><cbc:TaxAmount currencyID="USD">23.10</cbc:TaxAmount></cac:TaxTotal>
  <cac:LegalMonetaryTotal>
    <cbc:LineExtensionAmount currencyID="EUR">100.000</cbc:LineExtensionAmount>
    <cbc:TaxExclusiveAmount currencyID="EUR">100</cbc:TaxExclusiveAmount>
    <cbc:TaxInclusiveAmount currencyID="EUR">121.00</cbc:TaxInclusiveAmount>
    <cbc:PayableAmount currencyID="EUR">121.00</cbc:PayableAmount>
  </cac:LegalMonetaryTotal>
  <cac:InvoiceLine><cbc:ID>1</cbc:ID>
    <cbc:InvoicedQuantity unitCode="HUR">2.5</cbc:InvoicedQuantity>
    <cbc:LineExtensionAmount currencyID="EUR">100.00</cbc:LineExtensionAmount>
    <cac:Item><cbc:Name>Consulting</cbc:Name>
      <cac:ClassifiedTaxCategory><cbc:ID>S</cbc:ID><cbc:Percent>21</cbc:Percent>
        <cac:TaxScheme><cbc:ID>VAT</cbc:ID></cac:TaxScheme></cac:ClassifiedTaxCategory>
    </cac:Item>
  </cac:InvoiceLine>
</Invoice>"#;
        let r = read(xml).unwrap();
        assert_eq!(r.due_date.as_deref(), Some("2026-12-31"));
        assert_eq!(r.order_reference, "PO-9");
        assert_eq!(r.seller.name, "Papier SA");
        assert_eq!(r.seller.endpoint.unwrap().to_string(), "0208:0123456749");
        assert_eq!(r.tax_minor, 2_100, "the document currency's VAT");
        assert_eq!(r.line_total_minor, 10_000);
        assert_eq!(r.lines[0].unit, "HUR");
        assert_eq!(r.lines[0].quantity, "2.5");
        assert_eq!(r.lines[0].rate_bps, 2_100);
        assert_eq!(r.iban.as_deref(), Some("BE68539007547034"));
        assert!(r.problems.is_empty(), "{:?}", r.problems);
    }

    #[test]
    fn what_is_not_an_invoice_is_refused() {
        for (xml, says) in [
            ("not xml", "not readable XML"),
            ("<Order/>", "Order is not an e-invoice"),
            (
                "<!DOCTYPE x [<!ENTITY a \"aaaa\">]><Invoice>&a;</Invoice>",
                "not readable XML",
            ),
            ("<Invoice/>", "currency"),
            (
                "<Invoice><DocumentCurrencyCode>EUR</DocumentCurrencyCode></Invoice>",
                "totals",
            ),
        ] {
            let e = read(xml).unwrap_err();
            assert!(e.contains(says), "{xml}: {e}");
        }
        let huge = "x".repeat(MAX_XML + 1);
        assert!(read(&huge).unwrap_err().contains("at most"));
    }

    #[test]
    fn rates_and_amounts() {
        assert_eq!(bps("19"), 1900);
        assert_eq!(bps("7.5"), 750);
        assert_eq!(bps("5.50"), 550);
        let eur = Currency::parse("EUR").unwrap();
        assert_eq!(minor(eur, "20.000", "x"), Ok(2000));
        assert_eq!(minor(eur, "20", "x"), Ok(2000));
        assert_eq!(minor(eur, "-0.50", "x"), Ok(-50));
        assert!(minor(eur, "20.001", "x").is_err());
    }
}
