"""Payment service. Clients retry charge() after timeouts; retries must be safe."""
from payments.gateway import Gateway
from payments.models import ChargeRequest, Payment
from payments.store import PaymentStore


class PaymentService:
    def __init__(self, gateway: Gateway, store: PaymentStore):
        self.gateway = gateway
        self.store = store
