# Payments service

- `PaymentService.charge()` must be idempotent per `idempotency_key`: clients retry after timeouts.
