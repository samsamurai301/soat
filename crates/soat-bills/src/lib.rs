//! Bills: the e-invoices and credit notes a shop receives from its
//! suppliers.
//!
//! A supplier's Peppol BIS Billing 3.0 document (UBL), XRechnung or the
//! XML of a Factur-X / ZUGFeRD invoice (CII) is read by
//! [`soat_core::received::read`] and kept with what it says: who sent it,
//! the amounts, the due date and where to pay, and any sums that do not
//! add up. Staff look it over and approve or reject it; whoever pays it
//! marks it paid. The same supplier's number is taken once, so a bill sent
//! twice (by email and over Peppol, say) is not paid twice.
//!
//! The original XML is kept unchanged, since it is the legal invoice.

use serde_json::json;
use soat_core::received::{self, Received};
use soat_core::{id_kind, Permission};
use soat_module::Module;
use soat_tenancy::{Tenant, TenantListing, TenantTx};
use zapline::db::{sqlx, Db, ListParams, Paged};
use zapline::embed::Dir;
use zapline::prelude::*;

id_kind!(BillId, BillKind, "bill");

/// See the shop's bills.
pub const BILLS_READ: Permission = Permission::new("bills:read", "See bills").for_staff();
/// Take in bills, note on them and reject them.
pub const BILLS_WRITE: Permission =
    Permission::new("bills:write", "Take in and reject bills").for_staff();
/// Approve bills for payment and mark them paid. Not given to staff by
/// default.
pub const BILLS_APPROVE: Permission =
    Permission::new("bills:approve", "Approve bills and mark them paid");

/// The largest XML `POST /api/bills` takes, in bytes.
pub const MAX_XML: usize = 2 * 1024 * 1024 - 64 * 1024;

/// The bills module.
pub struct Bills;

impl Module for Bills {
    fn name(&self) -> &'static str {
        "bills"
    }

    fn depends_on(&self) -> &'static [&'static str] {
        &["tenancy", "events"]
    }

    fn migrations(&self) -> Option<Dir> {
        Some(zapline::embed!("migrations"))
    }

    fn permissions(&self) -> &'static [Permission] {
        &[BILLS_READ, BILLS_WRITE, BILLS_APPROVE]
    }

    fn mount(&self, app: App) -> App {
        app.mount((list_bills, receive_bill, get_bill, update_bill, bill_xml))
    }
}

/// One line of a bill.
#[model]
pub struct BillLine {
    pub name: String,
    /// As written, e.g. `3` or `2.5`.
    pub quantity: String,
    /// e.g. `C62` (pieces) or `HUR` (hours).
    pub unit: String,
    pub net_minor: i64,
    /// The VAT category, e.g. `S`.
    pub category: String,
    /// e.g. `1900` for 19%.
    pub rate_bps: i64,
}

/// A bill a supplier sent the shop.
#[model]
#[derive(sqlx::FromRow)]
pub struct Bill {
    /// e.g. `bill_01jdx3k9q8m2v4t6w7y0z1a2b3`.
    pub id: String,
    /// The supplier's number for it.
    pub number: String,
    /// A credit note: the supplier takes the amounts back.
    pub credit_note: bool,
    /// `ubl` or `cii`.
    pub syntax: String,
    /// `YYYY-MM-DD`.
    pub issue_date: String,
    /// `YYYY-MM-DD`, when the supplier gave one.
    pub due_date: Option<String>,
    pub currency: String,
    pub supplier_name: String,
    pub supplier_vat: Option<String>,
    /// The supplier's Peppol id, e.g. `0208:0123456749`.
    pub supplier_endpoint: Option<String>,
    /// Who the bill is made out to.
    pub buyer_name: String,
    pub buyer_vat: Option<String>,
    /// What the shop asked its suppliers to quote.
    pub buyer_reference: String,
    /// The shop's purchase order.
    pub order_reference: String,
    pub net_minor: i64,
    pub tax_minor: i64,
    pub gross_minor: i64,
    /// What is left to pay.
    pub payable_minor: i64,
    /// Where to pay by transfer.
    pub iban: Option<String>,
    pub payment_terms: String,
    #[sqlx(json)]
    pub lines: Vec<BillLine>,
    /// What does not add up, by rule, e.g. `BR-CO-15: …`; check these
    /// with the supplier before paying.
    pub problems: Vec<String>,
    /// `received`, `approved`, `rejected` or `paid`.
    pub status: String,
    /// How it came: `upload`, `email`, `peppol` or what the caller said.
    pub source: String,
    /// Staff's note.
    pub note: String,
    pub created_at: String,
    pub updated_at: String,
}

const COLUMNS: &str = "id, number, credit_note, syntax, issue_date, due_date, currency, \
     supplier_name, supplier_vat, supplier_endpoint, buyer_name, buyer_vat, buyer_reference, \
     order_reference, net_minor, tax_minor, gross_minor, payable_minor, iban, payment_terms, \
     lines, problems, status, source, note, \
     to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS created_at, \
     to_char(updated_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS updated_at";

/// Body of `POST /api/bills`.
#[model]
pub struct NewBill {
    /// The e-invoice's XML: UBL `Invoice` or `CreditNote`, or CII
    /// `CrossIndustryInvoice`; up to 2 MB.
    pub xml: String,
    /// How it came, e.g. `email` or `peppol`; `upload` when not given.
    #[validate(length(max = 40))]
    pub source: Option<String>,
}

/// Body of `PATCH /api/bills/{id}`: only what is sent changes.
#[model]
pub struct BillChange {
    /// `received`, `approved`, `rejected` or `paid`.
    pub status: Option<String>,
    #[validate(length(max = 2000))]
    pub note: Option<String>,
}

/// Which bills `GET /api/bills` lists.
#[model]
pub struct BillQuery {
    /// Only bills in this status.
    pub status: Option<String>,
}

fn invalid(message: impl Into<String>) -> Error {
    Error::unprocessable(message.into()).with_code("invalid_einvoice")
}

/// The bills the shop received, newest first (`bills:read`). `?status=`
/// filters, `?q=` searches the number and the supplier.
#[get("/api/bills", tag = "bills")]
async fn list_bills(db: Db, tenant: Tenant, params: ListParams) -> Result<Json<Paged<Bill>>> {
    let mut tx = tenant.begin_for(&db, &BILLS_READ).await?;
    let page = TenantListing::new("bills", COLUMNS)
        .default_sort("-id")
        .sortable(["issue_date", "due_date", "gross_minor", "supplier_name"])
        .search(["number", "supplier_name", "supplier_vat"])
        .filter_text("status")
        .filter_text("currency")
        .fetch(&mut tx, &params)
        .await?;
    tx.commit().await?;
    Ok(Json(page))
}

/// The supplier's VAT number, else its Peppol id, else its name.
fn supplier_key(r: &Received) -> String {
    r.seller
        .vat_number
        .as_ref()
        .map(|v| v.replace(' ', "").to_ascii_uppercase())
        .or_else(|| r.seller.endpoint.as_ref().map(ToString::to_string))
        .unwrap_or_else(|| r.seller.name.trim().to_lowercase())
}

/// Take in a supplier's e-invoice or credit note (`bills:write`): Peppol
/// BIS Billing 3.0 or other UBL 2.1, XRechnung, or the XML of a Factur-X
/// or ZUGFeRD invoice. What it says is read and kept with the XML; sums
/// that do not add up are listed in `problems`. XML that is not an
/// e-invoice is a 422 `invalid_einvoice`; a number the same supplier sent
/// before is a 409 `duplicate_bill`. Publishes `bill.received`.
#[post("/api/bills", tag = "bills", status = 201)]
async fn receive_bill(
    db: Db,
    tenant: Tenant,
    Valid(Json(body)): Valid<Json<NewBill>>,
) -> Result<(StatusCode, Json<Bill>)> {
    if body.xml.len() > MAX_XML {
        return Err(invalid("an e-invoice is at most 2 MB"));
    }
    let r = received::read(&body.xml).map_err(invalid)?;
    let source = match body.source.as_deref().map(str::trim) {
        None | Some("") => "upload".to_owned(),
        Some(s) => s.to_lowercase(),
    };
    let lines: Vec<BillLine> = r
        .lines
        .iter()
        .map(|l| BillLine {
            name: l.name.clone(),
            quantity: l.quantity.clone(),
            unit: l.unit.clone(),
            net_minor: l.net_minor,
            category: l.category.clone(),
            rate_bps: l.rate_bps,
        })
        .collect();
    let id = BillId::new();
    let mut tx = tenant.begin_for(&db, &BILLS_WRITE).await?;
    let bill: Option<Bill> = sqlx::query_as(&format!(
        "INSERT INTO bills (id, tenant_id, number, credit_note, syntax, issue_date, due_date, \
         currency, supplier_key, supplier_name, supplier_vat, supplier_endpoint, buyer_name, \
         buyer_vat, buyer_reference, order_reference, net_minor, tax_minor, gross_minor, \
         payable_minor, iban, payment_terms, lines, problems, status, source, xml) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, \
         $18, $19, $20, $21, $22, $23, $24, 'received', $25, $26) \
         ON CONFLICT (tenant_id, supplier_key, number, credit_note) DO NOTHING \
         RETURNING {COLUMNS}"
    ))
    .bind(id.as_str())
    .bind(tenant.id())
    .bind(&r.number)
    .bind(r.credit_note)
    .bind(r.syntax.name())
    .bind(&r.issue_date)
    .bind(&r.due_date)
    .bind(r.currency.as_str())
    .bind(supplier_key(&r))
    .bind(&r.seller.name)
    .bind(&r.seller.vat_number)
    .bind(r.seller.endpoint.as_ref().map(ToString::to_string))
    .bind(&r.buyer.name)
    .bind(&r.buyer.vat_number)
    .bind(&r.buyer_reference)
    .bind(&r.order_reference)
    .bind(r.net_minor)
    .bind(r.tax_minor)
    .bind(r.gross_minor)
    .bind(r.payable_minor)
    .bind(&r.iban)
    .bind(&r.payment_terms)
    .bind(sqlx::types::Json(&lines))
    .bind(&r.problems)
    .bind(&source)
    .bind(&body.xml)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(bill) = bill else {
        return Err(
            Error::conflict(format!("{} sent bill {} before", r.seller.name, r.number))
                .with_code("duplicate_bill"),
        );
    };
    tenant.publish(&mut tx, "bill.received", &bill).await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(bill)))
}

async fn find(tx: &mut TenantTx, tenant: &Tenant, id: &str) -> Result<Bill> {
    let id = BillId::parse(id).map_err(|_| Error::not_found())?;
    let bill: Option<Bill> = sqlx::query_as(&format!(
        "SELECT {COLUMNS} FROM bills WHERE tenant_id = $1 AND id = $2"
    ))
    .bind(tenant.id())
    .bind(id.as_str())
    .fetch_optional(&mut **tx)
    .await?;
    bill.ok_or_else(Error::not_found)
}

/// A bill with its lines and problems (`bills:read`).
#[get("/api/bills/{id}", tag = "bills")]
async fn get_bill(db: Db, tenant: Tenant, Path(id): Path<String>) -> Result<Json<Bill>> {
    let mut tx = tenant.begin_for(&db, &BILLS_READ).await?;
    let bill = find(&mut tx, &tenant, &id).await?;
    tx.commit().await?;
    Ok(Json(bill))
}

/// The bill's XML as the supplier sent it (`bills:read`).
#[get("/api/bills/{id}/xml", tag = "bills")]
async fn bill_xml(db: Db, tenant: Tenant, Path(id): Path<String>) -> Result<Response> {
    let mut tx = tenant.begin_for(&db, &BILLS_READ).await?;
    let bill = find(&mut tx, &tenant, &id).await?;
    let (xml,): (String,) =
        sqlx::query_as("SELECT xml FROM bills WHERE tenant_id = $1 AND id = $2")
            .bind(tenant.id())
            .bind(&bill.id)
            .fetch_one(&mut *tx)
            .await?;
    tx.commit().await?;
    let name: String = bill
        .number
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let mut res = xml.into_response();
    let h = res.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/xml; charset=utf-8"),
    );
    if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"bill-{name}.xml\"")) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    Ok(res)
}

/// Approve, reject or mark a bill paid, or note on it. Rejecting, taking
/// a bill back to `received` and notes need `bills:write`; `approved` and
/// `paid` need `bills:approve`. A paid bill keeps its status (409
/// `bill_paid`). Publishes `bill.updated`.
#[patch("/api/bills/{id}", tag = "bills")]
async fn update_bill(
    db: Db,
    tenant: Tenant,
    Path(id): Path<String>,
    Valid(Json(body)): Valid<Json<BillChange>>,
) -> Result<Json<Bill>> {
    let status = body.status.as_deref().map(str::trim);
    let permission = match status {
        None | Some("received" | "rejected") => &BILLS_WRITE,
        Some("approved" | "paid") => &BILLS_APPROVE,
        Some(other) => {
            return Err(Error::unprocessable(format!(
                "{other} is not a bill status: received, approved, rejected or paid"
            ))
            .with_code("invalid_status"))
        }
    };
    let mut tx = tenant.begin_for(&db, permission).await?;
    let bill = find(&mut tx, &tenant, &id).await?;
    if let Some(s) = status {
        if bill.status == "paid" && s != "paid" {
            return Err(Error::conflict("the bill is paid").with_code("bill_paid"));
        }
    }
    let bill: Bill = sqlx::query_as(&format!(
        "UPDATE bills SET status = COALESCE($3, status), note = COALESCE($4, note), \
         updated_at = now() WHERE tenant_id = $1 AND id = $2 RETURNING {COLUMNS}"
    ))
    .bind(tenant.id())
    .bind(&bill.id)
    .bind(status)
    .bind(body.note.as_deref().map(str::trim))
    .fetch_one(&mut *tx)
    .await?;
    tenant
        .publish(
            &mut tx,
            "bill.updated",
            &json!({ "id": bill.id, "status": bill.status, "number": bill.number,
                     "supplier_name": bill.supplier_name }),
        )
        .await?;
    tx.commit().await?;
    Ok(Json(bill))
}
