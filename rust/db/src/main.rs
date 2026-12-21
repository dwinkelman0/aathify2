use anyhow::Result;
use chrono::Utc;
use clap::{Parser, Subcommand};
use serde_json::json;
use srs_db::{DbSession, ReviewInput};
use uuid::Uuid;

#[derive(Parser)]
#[command(name = "srs-db")]
struct Cli {
    #[arg(long, env = "DATABASE_URL")]
    database_url: String,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    MigrateStatus,
    CreateDeck {
        name: String,
        description: Option<String>,
    },
    CreateCard {
        deck_id: Uuid,
        front: String,
        back: String,
    },
    Review {
        card_id: Uuid,
        rating: i16,
        #[arg(long, default_value_t = 0.9)]
        retention: f64,
        #[arg(long, default_value_t = 1.0)]
        interval_after: f64,
        #[arg(long)]
        stability_after: Option<f64>,
        #[arg(long)]
        difficulty_after: Option<f64>,
    },
    DeleteDeck {
        deck_id: Uuid,
    },
    DeleteCard {
        card_id: Uuid,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    if matches!(cli.command, Command::MigrateStatus) {
        println!(
            "migrations run via Flyway; DATABASE_URL={}",
            cli.database_url
        );
        return Ok(());
    }
    let db = DbSession::connect(&cli.database_url).await?;
    match cli.command {
        Command::MigrateStatus => unreachable!(),
        Command::CreateDeck { name, description } => {
            let id = db.create_deck(&name, description.as_deref()).await?;
            println!("{id}");
        }
        Command::CreateCard {
            deck_id,
            front,
            back,
        } => {
            let id = db.create_card(deck_id, &front, &back).await?;
            println!("{id}");
        }
        Command::Review {
            card_id,
            rating,
            retention,
            interval_after,
            stability_after,
            difficulty_after,
        } => {
            let applied = db
                .push_review(ReviewInput {
                    review_id: Uuid::new_v4(),
                    card_id,
                    reviewed_at: Utc::now(),
                    rating,
                    requested_retention: retention,
                    interval_before: 0.0,
                    interval_after,
                    ease_before: 2.5,
                    ease_after: 2.5,
                    stability_before: None,
                    stability_after,
                    difficulty_before: None,
                    difficulty_after,
                    duration_ms: 0,
                    metadata: json!({}),
                    origin_node_id: None,
                })
                .await?;
            println!("{applied}");
        }
        Command::DeleteDeck { deck_id } => {
            db.delete_deck(deck_id).await?;
            println!("deleted {deck_id}");
        }
        Command::DeleteCard { card_id } => {
            db.delete_card(card_id).await?;
            println!("deleted {card_id}");
        }
    }
    Ok(())
}
