-- The e-invoices and credit notes a shop received from its suppliers.
CREATE TABLE bills (
    id TEXT PRIMARY KEY,
    tenant_id TEXT NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    number TEXT NOT NULL,
    credit_note BOOLEAN NOT NULL,
    syntax TEXT NOT NULL CHECK (syntax IN ('ubl', 'cii')),
    issue_date TEXT NOT NULL,
    due_date TEXT,
    currency TEXT NOT NULL,
    -- The supplier's VAT number, Peppol id or lowercased name: with the
    -- number, what makes a bill the same bill.
    supplier_key TEXT NOT NULL,
    supplier_name TEXT NOT NULL,
    supplier_vat TEXT,
    supplier_endpoint TEXT,
    buyer_name TEXT NOT NULL,
    buyer_vat TEXT,
    buyer_reference TEXT NOT NULL,
    order_reference TEXT NOT NULL,
    net_minor BIGINT NOT NULL,
    tax_minor BIGINT NOT NULL,
    gross_minor BIGINT NOT NULL,
    payable_minor BIGINT NOT NULL,
    iban TEXT,
    payment_terms TEXT NOT NULL,
    lines JSONB NOT NULL,
    problems TEXT[] NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('received', 'approved', 'rejected', 'paid')),
    source TEXT NOT NULL,
    note TEXT NOT NULL DEFAULT '',
    xml TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE UNIQUE INDEX bills_once ON bills (tenant_id, supplier_key, number, credit_note);
CREATE INDEX bills_by_status ON bills (tenant_id, status, id);

ALTER TABLE bills ENABLE ROW LEVEL SECURITY;
ALTER TABLE bills FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON bills
    USING (tenant_id = current_setting('soat.tenant', true))
    WITH CHECK (tenant_id = current_setting('soat.tenant', true));
