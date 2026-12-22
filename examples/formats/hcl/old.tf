# demo terraform
locals {
  env    = "dev"
  region = "us-east-1"
  ports  = [80, 443]
}

resource "aws_instance" "web" {
  ami           = "ami-123"
  instance_type = var.instance_type
  tags = {
    Name = "old"
  }
}
