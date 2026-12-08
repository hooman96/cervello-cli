"""Payment service. Clients retry charge() after timeouts; retries must be safe."""
from payments.gateway import Gateway
from payments.models import ChargeRequest, Payment
from payments.store import PaymentStore


class PaymentService:
    def __init__(self, gateway: Gateway, store: PaymentStore):
        self.gateway = gateway
        self.store = store

    def charge(self, request: ChargeRequest) -> Payment:
        payment = self.gateway.charge(
            customer=request.customer,
            amount=request.amount,
            idempotency_key=request.idempotency_key,
        )
        self.store.save(payment)
        return payment
