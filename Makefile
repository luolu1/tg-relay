BIN := tg-relay

.PHONY: help build release check test run clean

help:
	@echo "tg-relay (Rust) 常用命令："
	@echo "  make build       调试构建"
	@echo "  make release     发布构建（部署用，产物 target/release/tg-relay）"
	@echo "  make check       快速类型检查"
	@echo "  make test        运行单元测试（自动隔离到 /tmp 测试库，不碰生产数据）"
	@echo "  make run         本地运行（读取 .env）"
	@echo "  make clean       清理构建产物"

build:
	cargo build

release:
	cargo build --release

check:
	cargo check

test:
	cargo test

run:
	cargo run --release

clean:
	cargo clean
