import unittest

from payments.gateway import Gateway
from payments.service import PaymentService
from payments.store import PaymentStore


class ServiceConstructionTest(unittest.TestCase):
    def test_constructs(self):
        svc = PaymentService(Gateway(), PaymentStore())
        self.assertIsNotNone(svc.store)


if __name__ == "__main__":
    unittest.main()
