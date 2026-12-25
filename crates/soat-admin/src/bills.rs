//! Bills: the e-invoices suppliers sent, taken in from their XML, looked
//! over, approved or rejected, and marked paid.

use serde_json::{json, Value};
use zapline::db::Db;
use zapline::multipart::Multipart;
use zapline::prelude::*;

use crate::settings::Fields;
use crate::util::{encode, message, money};
use crate::{Ctx, Shared};

/// Which bills the list shows.
#[model]
pub struct BillsQuery {
    /// `received` (the default), `approved`, `paid`, `rejected` or `all`.
    pub status: Option<String>,
}

/// `1900` as `19%`, `750` as `7.5%`.
fn rate(bps: i64) -> String {
    let whole = bps / 100;
    match bps % 100 {
        0 => format!("{whole}%"),
        f if f % 10 == 0 => format!("{whole}.{}%", f / 10),
        f => format!("{whole}.{f:02}%"),
    }
}

fn view(b: &Value) -> Value {
    let currency = b["currency"].as_str().unwrap_or_default();
    let m = |k: &str| json!(money(b[k].as_i64().unwrap_or(0), currency));
    let mut v = b.clone();
    v["net"] = m("net_minor");
    v["tax"] = m("tax_minor");
    v["gross"] = m("gross_minor");
    v["payable"] = m("payable_minor");
    v["kind"] = json!(if b["credit_note"] == true {
        "Credit note"
    } else {
        "Invoice"
    });
    let status = b["status"].as_str().unwrap_or_default();
    v["can_approve"] = json!(matches!(status, "received" | "rejected"));
    v["can_reject"] = json!(matches!(status, "received" | "approved"));
    v["can_pay"] = json!(status == "approved");
    v["lines"] = Value::Array(
        b["lines"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|l| {
                let mut l = l.clone();
                l["net"] = json!(money(l["net_minor"].as_i64().unwrap_or(0), currency));
                l["rate"] = json!(rate(l["rate_bps"].as_i64().unwrap_or(0)));
                l
            })
            .collect(),
    );
    v
}

async fn list_page(cx: &mut Ctx, status: &str) -> std::result::Result<(), Box<Response>> {
    let filter = if status == "all" {
        String::new()
    } else {
        format!("&status={status}")
    };
    let page = cx.get(&format!("/api/bills?limit=200{filter}")).await?;
    let items: Vec<Value> = page["items"]
        .as_array()
        .into_iter()
        .flatten()
        .map(view)
        .collect();
    cx.set("bills", Value::Array(items));
    cx.set("status", json!({ status: true, "name": status }));
    cx.set("page_title", json!("Bills"));
    Ok(())
}

fn status_of(q: Option<&str>) -> &'static str {
    match q {
        Some("approved") => "approved",
        Some("paid") => "paid",
        Some("rejected") => "rejected",
        Some("all") => "all",
        _ => "received",
    }
}

/// The bills suppliers sent, waiting ones first, and a form to take one in.
#[get("/admin/{shop}/bills", tag = "admin")]
pub(crate) async fn list(
    s: State<Shared>,
    db: Db,
    headers: HeaderMap,
    conn: ConnInfo,
    Path(shop): Path<String>,
    Query(q): Query<BillsQuery>,
) -> Result<Response> {
    let mut cx = page!(Ctx::open(s.0, db, &headers, conn, &shop, "orders").await);
    if let Err(page) = list_page(&mut cx, status_of(q.status.as_deref())).await {
        return Ok(*page);
    }
    Ok(cx.render("bills", StatusCode::OK))
}

/// Take in a supplier's e-invoice from its XML file (`file`).
#[post("/admin/{shop}/bills", tag = "admin")]
pub(crate) async fn upload(
    s: State<Shared>,
    db: Db,
    headers: HeaderMap,
    conn: ConnInfo,
    Path(shop): Path<String>,
    mut form: Multipart,
) -> Result<Response> {
    let mut cx = page!(Ctx::open(s.0, db, &headers, conn, &shop, "orders").await);
    let mut xml = None;
    while let Ok(Some(field)) = form.next_field().await {
        if field.name() == Some("file") {
            xml = field
                .bytes()
                .await
                .ok()
                .map(|b| String::from_utf8_lossy(&b).into_owned());
            break;
        }
    }
    let (status, out) = match xml {
        Some(xml) if !xml.trim().is_empty() => {
            cx.call(
                Method::POST,
                "/api/bills",
                Some(&json!({ "xml": xml, "source": "upload" })),
            )
            .await
        }
        _ => (422, json!({ "error": "Choose the e-invoice's XML file." })),
    };
    match status {
        201 => {
            let id = out["id"].as_str().unwrap_or_default();
            return Ok(Redirect::to(&format!("/admin/{shop}/bills/{}", encode(id))).into_response());
        }
        401 => return Ok(crate::to_login()),
        403 => return Ok(cx.failed(status, &out)),
        _ => {}
    }
    cx.set("error", json!(message(&out)));
    if let Err(page) = list_page(&mut cx, "received").await {
        return Ok(*page);
    }
    Ok(cx.render("bills", StatusCode::UNPROCESSABLE_ENTITY))
}

/// One bill: who sent it, its lines and totals, what does not add up, and
/// what to do with it.
#[get("/admin/{shop}/bills/{id}", tag = "admin")]
pub(crate) async fn show(
    s: State<Shared>,
    db: Db,
    headers: HeaderMap,
    conn: ConnInfo,
    Path((shop, id)): Path<(String, String)>,
) -> Result<Response> {
    let mut cx = page!(Ctx::open(s.0, db, &headers, conn, &shop, "orders").await);
    let bill = page!(cx.get(&format!("/api/bills/{}", encode(&id))).await);
    cx.set(
        "page_title",
        json!(format!(
            "{} {}",
            bill["supplier_name"].as_str().unwrap_or_default(),
            bill["number"].as_str().unwrap_or_default()
        )),
    );
    cx.set("bill", view(&bill));
    Ok(cx.render("bill", StatusCode::OK))
}

/// The bill's XML as the supplier sent it.
#[get("/admin/{shop}/bills/{id}/xml", tag = "admin")]
pub(crate) async fn download(
    s: State<Shared>,
    db: Db,
    headers: HeaderMap,
    conn: ConnInfo,
    Path((shop, id)): Path<(String, String)>,
) -> Result<Response> {
    let cx = page!(Ctx::open(s.0, db, &headers, conn, &shop, "orders").await);
    Ok(cx
        .download(&format!("/api/bills/{}/xml", encode(&id)))
        .await)
}

/// Approve, reject, mark paid or note on a bill.
#[post("/admin/{shop}/bills/{id}/{action}", tag = "admin")]
pub(crate) async fn act(
    s: State<Shared>,
    db: Db,
    headers: HeaderMap,
    conn: ConnInfo,
    Path((shop, id, action)): Path<(String, String, String)>,
    raw: Bytes,
) -> Result<Response> {
    let cx = page!(Ctx::open(s.0, db, &headers, conn, &shop, "orders").await);
    let body = match action.as_str() {
        "approve" => json!({ "status": "approved" }),
        "reject" => json!({ "status": "rejected" }),
        "pay" => json!({ "status": "paid" }),
        "note" => json!({ "note": Fields::parse(&raw).get("note") }),
        _ => return Err(Error::not_found()),
    };
    let path = format!("/api/bills/{}", encode(&id));
    let (status, out) = cx.call(Method::PATCH, &path, Some(&body)).await;
    Ok(match status {
        200 => Redirect::to(&format!("/admin/{shop}/bills/{}", encode(&id))).into_response(),
        401 => crate::to_login(),
        _ => cx.failed(status, &out),
    })
}
