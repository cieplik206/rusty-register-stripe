//! The plugin installed in a storefront of the pinned core, on PostgreSQL, paying through a local
//! Stripe over HTTP (`mock`). Every scenario goes through the storefront's own checkout and pages.

mod counter;
mod mock;
mod support;

mod admin;
mod availability;
mod checkout;
mod legacy;
mod pages;
mod refunds;
mod retries;
mod returns;
mod webhooks;
