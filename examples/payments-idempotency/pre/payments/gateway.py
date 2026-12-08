import itertools

from payments.models import Payment


class Gateway:
    """Fake card gateway. Every call moves real money."""

    def __init__(self):
        self._ids = itertools.count(1)
        self.calls = 0

    def charge(self, customer: str, amount: int, idempotency_key: str) -> Payment:
        self.calls += 1
        return Payment(id=f"pay_{next(self._ids)}", customer=customer, amount=amount, idempotency_key=idempotency_key)
