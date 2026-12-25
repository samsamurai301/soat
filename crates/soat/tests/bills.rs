//! L6: bills: suppliers' e-invoices received, checked, approved and paid.
#![cfg(feature = "bills")]

mod common;

use serde_json::{json, Value};
use soat_core::einvoice::{example, xml, Format};
use zapline::test::{MultipartForm, TestClient};

async fn send(
    client: &TestClient,
    t: &str,
    shop: &str,
    method: &str,
    path: &str,
    body: Value,
    status: u16,
) -> Value {
    let req = match method {
        "POST" => client.post(path),
        "PATCH" => client.patch(path),
        _ => client.get(path),
    }
    .header("x-soat-tenant", shop)
    .bearer(t);
    let req = if body.is_null() { req } else { req.json(&body) };
    let res = req.send().await;
    let text = res.text();
    assert_eq!(res.status().as_u16(), status, "{method} {path}: {text}");
    serde_json::from_str(&text).unwrap_or(Value::Null)
}

#[tokio::test]
async fn shops_take_in_check_and_pay_their_suppliers_bills() {
    let (client, t) = common::with_tenants(&["acme", "globex"]).await;
    let mut doc = example();
    doc.iban = Some("DE89370400440532013000".into());

    // Peppol UBL and XRechnung CII are both read; the totals come along.
    let ubl = xml(&doc, Format::Peppol);
    let bill = send(
        &client,
        &t,
        "acme",
        "POST",
        "/api/bills",
        json!({ "xml": ubl, "source": "peppol" }),
        201,
    )
    .await;
    let id = bill["id"].as_str().unwrap().to_owned();
    assert!(id.starts_with("bill_"));
    assert_eq!(bill["number"], "INV-2026-00001");
    assert_eq!(bill["syntax"], "ubl");
    assert_eq!(bill["supplier_name"], "Beispiel GmbH");
    assert_eq!(bill["supplier_vat"], "DE123456789");
    assert_eq!(bill["gross_minor"], doc.grand_total());
    assert_eq!(bill["payable_minor"], doc.due());
    assert_eq!(bill["iban"], "DE89370400440532013000");
    assert_eq!(bill["lines"].as_array().unwrap().len(), 2);
    assert_eq!(bill["lines"][0]["rate_bps"], 1900);
    assert_eq!(bill["problems"], json!([]));
    assert_eq!(bill["status"], "received");
    assert_eq!(bill["source"], "peppol");

    // The same supplier's number again is refused, also in the other
    // syntax; another number is a new bill.
    let e = send(
        &client,
        &t,
        "acme",
        "POST",
        "/api/bills",
        json!({ "xml": xml(&doc, Format::XRechnung) }),
        409,
    )
    .await;
    assert_eq!(e["code"], "duplicate_bill");
    doc.number = "INV-2026-00002".into();
    let cii = xml(&doc, Format::XRechnung).replace(
        "<ram:GrandTotalAmount>34.50</ram:GrandTotalAmount>",
        "<ram:GrandTotalAmount>35.50</ram:GrandTotalAmount>",
    );
    let second = send(
        &client,
        &t,
        "acme",
        "POST",
        "/api/bills",
        json!({ "xml": cii }),
        201,
    )
    .await;
    assert_eq!(second["syntax"], "cii");
    assert_eq!(second["source"], "upload");
    let problems: Vec<&str> = second["problems"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p.as_str().unwrap())
        .collect();
    assert!(
        problems.iter().any(|p| p.starts_with("BR-CO-15")),
        "{problems:?}"
    );

    // What is not an e-invoice.
    for xml in ["<Order/>", "not xml", "<!DOCTYPE x []><Invoice/>"] {
        let e = send(
            &client,
            &t,
            "acme",
            "POST",
            "/api/bills",
            json!({ "xml": xml }),
            422,
        )
        .await;
        assert_eq!(e["code"], "invalid_einvoice", "{xml}");
    }

    // Lists, newest first, by status; the XML comes back unchanged.
    let page = send(&client, &t, "acme", "GET", "/api/bills", Value::Null, 200).await;
    assert_eq!(page["items"].as_array().unwrap().len(), 2);
    assert_eq!(page["items"][0]["number"], "INV-2026-00002");
    let res = client
        .get(&format!("/api/bills/{id}/xml"))
        .header("x-soat-tenant", "acme")
        .bearer(&t)
        .send()
        .await;
    res.assert_status(200);
    assert!(res
        .headers()
        .get("content-type")
        .unwrap()
        .to_str()
        .unwrap()
        .starts_with("application/xml"));
    assert_eq!(res.text(), ubl);

    // Approve, then paid; a paid bill stays paid.
    let path = format!("/api/bills/{id}");
    let b = send(
        &client,
        &t,
        "acme",
        "PATCH",
        &path,
        json!({ "status": "approved", "note": "Checked against PO 1001" }),
        200,
    )
    .await;
    assert_eq!(b["status"], "approved");
    assert_eq!(b["note"], "Checked against PO 1001");
    send(
        &client,
        &t,
        "acme",
        "PATCH",
        &path,
        json!({ "status": "paid" }),
        200,
    )
    .await;
    let e = send(
        &client,
        &t,
        "acme",
        "PATCH",
        &path,
        json!({ "status": "rejected" }),
        409,
    )
    .await;
    assert_eq!(e["code"], "bill_paid");
    let e = send(
        &client,
        &t,
        "acme",
        "PATCH",
        &path,
        json!({ "status": "lost" }),
        422,
    )
    .await;
    assert_eq!(e["code"], "invalid_status");
    let paid = send(
        &client,
        &t,
        "acme",
        "GET",
        "/api/bills?status=paid",
        Value::Null,
        200,
    )
    .await;
    assert_eq!(paid["items"].as_array().unwrap().len(), 1);

    // Each change is in the event log.
    let events = send(
        &client,
        &t,
        "acme",
        "GET",
        "/api/events?kind=bill.updated",
        Value::Null,
        200,
    )
    .await;
    assert_eq!(events["items"].as_array().unwrap().len(), 2, "{events}");

    // Another shop sees none of it, and the same bill is new to it.
    for path in [path.clone(), format!("{path}/xml")] {
        send(&client, &t, "globex", "GET", &path, Value::Null, 404).await;
    }
    send(
        &client,
        &t,
        "globex",
        "PATCH",
        &path,
        json!({ "status": "paid" }),
        404,
    )
    .await;
    let page = send(&client, &t, "globex", "GET", "/api/bills", Value::Null, 200).await;
    assert_eq!(page["items"], json!([]));
    send(
        &client,
        &t,
        "globex",
        "POST",
        "/api/bills",
        json!({ "xml": ubl }),
        201,
    )
    .await;
}

#[tokio::test]
async fn staff_take_in_bills_but_do_not_approve_them() {
    let (client, admin) = common::with_tenants(&["acme"]).await;
    send(
        &client,
        &admin,
        "acme",
        "POST",
        "/api/staff",
        json!({ "email": "sam@example.com", "password": "a long password", "role": "staff" }),
        201,
    )
    .await;
    let session: Value = client
        .post("/api/auth/login")
        .json(&json!({ "email": "sam@example.com", "password": "a long password" }))
        .send()
        .await
        .json();
    let staff = session["token"].as_str().unwrap();
    let bill = send(
        &client,
        staff,
        "acme",
        "POST",
        "/api/bills",
        json!({ "xml": xml(&example(), Format::Cii) }),
        201,
    )
    .await;
    let path = format!("/api/bills/{}", bill["id"].as_str().unwrap());
    for status in ["approved", "paid"] {
        send(
            &client,
            staff,
            "acme",
            "PATCH",
            &path,
            json!({ "status": status }),
            403,
        )
        .await;
    }
    let b = send(
        &client,
        staff,
        "acme",
        "PATCH",
        &path,
        json!({ "status": "rejected", "note": "Not ours" }),
        200,
    )
    .await;
    assert_eq!(b["status"], "rejected");
    send(
        &client,
        &admin,
        "acme",
        "PATCH",
        &path,
        json!({ "status": "approved" }),
        200,
    )
    .await;
}

#[tokio::test]
async fn staff_take_in_and_decide_bills_in_the_admin() {
    let (client, _) = common::with_tenants(&["acme"]).await;
    let res = client
        .post("/admin/login")
        .form(&json!({ "email": common::ADMIN_EMAIL, "password": common::ADMIN_PASSWORD }))
        .send()
        .await;
    let cookie = format!("soat_admin={}", res.cookie("soat_admin").unwrap().value());
    let post = |path: &'static str, name: &'static str, body: String| {
        client
            .post(path)
            .header("cookie", &cookie)
            .multipart(MultipartForm::new().file("file", name, "application/xml", body))
            .send()
    };

    // Not an e-invoice: the list again, saying why.
    let res = post("/admin/acme/bills", "x.xml", "<Order/>".into()).await;
    res.assert_status(422);
    assert!(res.text().contains("Order is not an e-invoice"));

    let res = post(
        "/admin/acme/bills",
        "bill.xml",
        xml(&example(), Format::XRechnung),
    )
    .await;
    res.assert_status(303);
    let at = res.header("location").unwrap().to_owned();
    let page = client.get(&at).header("cookie", &cookie).send().await;
    page.assert_status(200);
    let html = page.text();
    assert!(html.contains("Beispiel GmbH INV-2026-00001"), "{html}");
    assert!(html.contains("Notebook &amp; pen"), "{html}");
    assert!(html.contains("19%"), "{html}");
    assert!(html.contains("Approve for payment"), "{html}");

    for action in ["approve", "pay"] {
        client
            .post(&format!("{at}/{action}"))
            .header("cookie", &cookie)
            .form(&json!({}))
            .send()
            .await
            .assert_status(303);
    }
    let html = client
        .get("/admin/acme/bills?status=paid")
        .header("cookie", &cookie)
        .send()
        .await
        .text();
    assert!(html.contains("Beispiel GmbH"), "{html}");
    let res = client
        .get(&format!("{at}/xml"))
        .header("cookie", &cookie)
        .send()
        .await;
    res.assert_status(200);
    assert!(res.text().starts_with("<?xml"));
}
