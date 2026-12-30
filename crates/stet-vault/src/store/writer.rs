//! Durability proof token returned only after a SQLCipher transaction commits under
//! `synchronous=FULL`.

/// Proof that one write transaction committed.
///
/// Its field is private to the store module, so no caller outside `store` can mint durability.
///
/// ```compile_fail
/// // The field is private: durability cannot be forged outside the store.
/// let _ack = stet_vault::store::DurableAck { tx_id: Some(1) };
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DurableAck {
    tx_id: Option<i64>,
}

impl DurableAck {
    pub(crate) fn new(tx_id: Option<i64>) -> Self {
        DurableAck { tx_id }
    }

    /// The committed transaction id when applicable; `None` for non-append writes.
    pub fn tx_id(&self) -> Option<i64> {
        self.tx_id
    }
}
