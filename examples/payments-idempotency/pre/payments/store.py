from payments.models import Payment


class PaymentStore:
    def __init__(self):
        self._by_key: dict[str, Payment] = {}

    def get_by_key(self, idempotency_key: str) -> Payment | None:
        return self._by_key.get(idempotency_key)

    def save(self, payment: Payment) -> None:
        self._by_key[payment.idempotency_key] = payment
