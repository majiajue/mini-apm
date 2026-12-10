# mini-apm Python 探针入口：PYTHONPATH 指向 python-agent/ 时由 site 自动加载
try:
    import mini_python

    mini_python.bootstrap()
except Exception as e:  # 探针失败绝不能拖累应用
    print('[minipy] bootstrap failed:', e)
