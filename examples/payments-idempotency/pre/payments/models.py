from dataclasses import dataclass


@dataclass(frozen=True)
class ChargeRequest:
    customer: str
    amount: int  # cents
    idempotency_key: str  # clients reuse this key when retrying after a timeout


@dataclass(frozen=True)
class Payment:
    id: str
    customer: str
    amount: int
    idempotency_key: str
