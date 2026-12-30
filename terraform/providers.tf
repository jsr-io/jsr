// Copyright 2024 the JSR authors. All rights reserved. MIT license.
terraform {
  required_version = ">= 1.17.1"
  backend "s3" {
    # wrangler r2 bucket create deno-registry3-staging-terraform
    bucket                      = "${var.gcp_project}-terraform"
    key                         = "terraform/state/default.tfstate"
    region                      = "auto"
    endpoints                   = { s3 = "https://c3f1be9953433bc0c6fcf7df942a5fea.r2.cloudflarestorage.com" }
    use_lockfile                = true
    use_path_style              = true
    skip_credentials_validation = true
    skip_metadata_api_check     = true
    skip_region_validation      = true
    skip_requesting_account_id  = true
    skip_s3_checksum            = true
  }
  required_providers {
    google = {
      source  = "hashicorp/google"
      version = ">= 6.0.0, < 7.0.0"
    }
    cloudflare = {
      source  = "cloudflare/cloudflare"
      version = ">= 5.19.1, < 6.0.0"
    }
    aws = {
      source  = "hashicorp/aws"
      version = ">= 5.0.0, < 6.0.0"
    }
    algolia = {
      source  = "k-yomo/algolia"
      version = ">= 0.6.0, < 0.7.0"
    }
  }
}

provider "google" {
  project = var.gcp_project
}

provider "cloudflare" {
  api_token = var.cloudflare_api_token
}

provider "algolia" {
  app_id  = var.algolia_app_id
  api_key = var.algolia_admin_api_key
}

provider "aws" {
  region     = "auto"
  access_key = cloudflare_account_token.buckets_rw.id
  secret_key = local.r2_secret_access_key

  skip_credentials_validation = true
  skip_region_validation      = true
  skip_requesting_account_id  = true

  endpoints {
    s3 = "https://${var.cloudflare_account_id}.r2.cloudflarestorage.com"
  }
}
