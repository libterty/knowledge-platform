from orders.consumer import handle_order_created


def test_reads_camel_case_id():
    assert handle_order_created({"orderId": "o1", "total": 3})["order"] == "o1"


def test_reads_snake_case_id():
    assert handle_order_created({"order_id": "o1", "total": 3})["order"] == "o1"
